//! crates/ramaria-service/src/chat/context/prompt.rs - Ramaria 提示装配与 Token 预算步骤
//!
//! 设计特点:
//! - 普通路径与统一注入池路径共用同一份素材结构，协调结果回写记忆上下文
//! - 注入池上限取配置值与后端上下文窗口四成的较小值，行为层与骨架不入池
//! - Token 预算：上下文窗口与输出上限取后端配置，协调路径放开整条 system_prompt 句截断
//! - 思考适配：仅 DeepSeek 且配置开启时注入思考开关 / 角色沉浸 / 对话温度
//! - 注入在预算裁剪之后执行，保证指令落在最终消息数组内（已含标记时幂等跳过）
//! - 隐私：日志只记请求 id 与长度口径，不记提示词与用户消息

use ramaria_core::config::{BackendSelection, RamariaConfig, RoleImmersion};
use ramaria_core::traits::{ChatMessage, ChatRequest, StorageBackend};
use ramaria_core::types::{BackendConfig, LlmProvider, MessageRole};
use ramaria_memory::chat::{LoadedPromptMaterial, PromptMaterialInputs, load_prompt_material};
use ramaria_memory::prompt::PROMPT_TEMPLATE_VERSION;
use ramaria_memory::prompt::builder::{assemble_prompt_coordinated, assemble_prompt_with_memory};
use ramaria_memory::token_budget::{self, TokenBudgetConfig};
use uuid::Uuid;

use super::{ROLE_IMMERSION_DIRECTIVE, ROLE_IMMERSION_MARKER};

// =========================================================
// 步骤实现：Prompt 装配与 Token 预算
// =========================================================

/// 步骤 12：系统 Prompt 装配（普通路径 / 协调预算路径）。
///
/// 参数:
/// - `preset_memory_context`: 调用方预置的记忆上下文（评测 full-context 对照）；
///   `Some` 时优先于脉络层选择产出。产品路径与普通评测路径传 `None`。
/// - `fallback_memory_context`: 纯文本降级路径（无 persona / 冷启动）的召回文本回退；
///   Structured 路径不使用（选择路径已由候选重建）。
/// - `context_window`: 后端上下文窗口 token 数；`Some` 时池上限取
///   `min(max_injection_tokens, window × 2 / 5)`，`None`（预览 / 测试）沿用配置值。
///
/// 返回:
/// - `(system_prompt, memory_context)`；协调路径可能裁剪 / 丢弃 RAG，返回值即最终记忆上下文
///   （普通路径为脉络层选择产出，预置上下文优先；Plain 路径优先预置、其次回退）。
pub(crate) async fn step_build_prompt(
    storage: &dyn StorageBackend,
    config: &RamariaConfig,
    inputs: &PromptMaterialInputs<'_>,
    preset_memory_context: Option<&str>,
    fallback_memory_context: Option<&str>,
    context_window: Option<usize>,
) -> (String, Option<String>) {
    let loaded = load_prompt_material(storage, inputs).await;

    if config.injection_budget.enabled {
        // 有效池上限：配置值与上下文窗口四成的较小值（行为层与固定骨架不入池）
        let mut budget_config = config.injection_budget.clone();
        if let Some(window) = context_window {
            budget_config.max_injection_tokens =
                budget_config.effective_max_injection_tokens(window);
        }

        // 协调路径：RAG 基座 + 注入层在统一 token 池内按可配顺序分配
        // （替代"整条 system_prompt 事后无差别截断 + RAG 独立成摊"）
        let built = match loaded {
            LoadedPromptMaterial::Plain(prompt) => {
                // 纯文本降级仅对 RAG 做协调裁剪（无注入层块）；
                // 预置上下文优先，其次回退到本次召回文本
                let plain_rag = preset_memory_context.or(fallback_memory_context);
                let alloc = token_budget::allocate_injection_budget(&[], plain_rag, &budget_config);
                ramaria_memory::prompt::builder::CoordinatedPrompt {
                    system_prompt: prompt,
                    memory_context: alloc.memory_context,
                    dropped: alloc.dropped,
                    pool_tokens: alloc.pool_tokens,
                    injected_tokens: alloc.injected_tokens,
                    fallback_truncated: alloc.fallback_truncated,
                }
            }
            LoadedPromptMaterial::Structured(ctx, render_cfg) => assemble_prompt_coordinated(
                &ctx,
                &render_cfg,
                &budget_config,
                preset_memory_context,
            ),
        };
        tracing::debug!(
            dropped = ?built.dropped,
            fallback_truncated = built.fallback_truncated,
            pool_tokens = built.pool_tokens,
            injected_tokens = built.injected_tokens,
            "注入协调预算已应用（system_prompt 内注入 + RAG）"
        );
        return (built.system_prompt, built.memory_context);
    }

    match loaded {
        LoadedPromptMaterial::Plain(prompt) => (
            prompt,
            preset_memory_context
                .or(fallback_memory_context)
                .map(str::to_string),
        ),
        LoadedPromptMaterial::Structured(ctx, render_cfg) => {
            let built = assemble_prompt_with_memory(&ctx, &render_cfg);
            let memory_context = preset_memory_context
                .map(str::to_string)
                .or(built.memory_context);
            (built.system_prompt, memory_context)
        }
    }
}

/// 步骤 13a：Token 预算裁剪（上下文窗口与输出上限取后端配置）。
///
/// 说明:
/// - 协调路径已在装配期约束 system_prompt 内注入，此处放开整条句截断，
///   避免对协调结果二次无差别裁剪；
/// - 超窗时记 warn（可能发生截断），不阻塞生成。
pub(crate) fn step_apply_token_budget(
    config: &RamariaConfig,
    backend: &BackendConfig,
    system_prompt: &str,
    memory_context: Option<&str>,
    history: &[ChatMessage],
    message: &str,
    request_id: Uuid,
) -> token_budget::BudgetedContext {
    let context_window = backend.capability.context_window as usize;
    let mut budget_config = TokenBudgetConfig::new(context_window, backend.max_tokens);
    if config.injection_budget.enabled {
        budget_config.system_prompt_reserve = context_window;
    }
    let budgeted = token_budget::apply_token_budget(
        system_prompt,
        memory_context,
        history,
        message,
        &budget_config,
    );

    if budgeted.estimated_tokens > context_window {
        tracing::warn!(
            request_id = %request_id,
            estimated = budgeted.estimated_tokens,
            window = context_window,
            "token 预算超出上下文窗口，可能发生截断"
        );
    }
    tracing::debug!(
        request_id = %request_id,
        estimated_tokens = budgeted.estimated_tokens,
        context_window = context_window,
        history_kept = budgeted.history.len(),
        history_original = history.len(),
        "token 预算已应用"
    );

    budgeted
}

/// 步骤 13b：构建 `ChatRequest`（预算裁剪结果 + 后端生成参数 + 思考适配）。
///
/// 说明:
/// - 思考开关：仅 DeepSeek 且 `chat_thinking` 开启时置 `Some(true)`，其余 `None`；
/// - 对话温度：`chat_temperature` 已配置时覆盖 `temperature`，未配置沿用后端值；
/// - 角色沉浸：仅 DeepSeek 且 `role_immersion` 非 off 时注入
///   （system 末尾 / 消息数组内首条 user 消息末尾）；
/// - 注入在 token 预算裁剪之后执行，保证指令落在最终消息数组内；
///   目标消息已含标记时跳过（幂等）。
pub(crate) fn step_build_request(
    backend: &BackendConfig,
    selection: &BackendSelection,
    budgeted: token_budget::BudgetedContext,
    message: &str,
    request_id: Uuid,
) -> ChatRequest {
    let mut system_prompt = budgeted.system_prompt;
    let mut history = budgeted.history;
    let mut user_message = message.to_string();

    // 仅 DeepSeek 生效；默认关闭时请求与既有行为逐字段一致
    if backend.provider == LlmProvider::DeepSeek {
        match selection.role_immersion {
            RoleImmersion::System => append_role_immersion_to_system(&mut system_prompt),
            RoleImmersion::User => {
                append_role_immersion_to_first_user(&mut history, &mut user_message);
            }
            RoleImmersion::Off => {}
        }
    }

    ChatRequest {
        system_prompt,
        memory_context: budgeted.memory_context,
        history,
        user_message,
        temperature: selection.chat_temperature.unwrap_or(backend.temperature),
        max_tokens: backend.max_tokens,
        enable_thinking: (backend.provider == LlmProvider::DeepSeek && selection.chat_thinking)
            .then_some(true),
        request_id,
        template_version: PROMPT_TEMPLATE_VERSION.to_string(),
    }
}

/// 将角色沉浸指令追加到 system prompt 末尾（已含标记时跳过，幂等）。
fn append_role_immersion_to_system(system_prompt: &mut String) {
    if system_prompt.contains(ROLE_IMMERSION_MARKER) {
        return;
    }
    if !system_prompt.is_empty() {
        system_prompt.push_str("\n\n");
    }
    system_prompt.push_str(ROLE_IMMERSION_DIRECTIVE);
}

/// 将角色沉浸指令追加到消息数组内首条 user 消息末尾。
///
/// 说明:
/// - 无历史 user 消息时退回当前用户消息（保证指令在最终消息数组内）；
/// - 目标消息已含标记时跳过（幂等）。
fn append_role_immersion_to_first_user(history: &mut [ChatMessage], user_message: &mut String) {
    match history.iter_mut().find(|msg| msg.role == MessageRole::User) {
        Some(first_user) => {
            if first_user.content.contains(ROLE_IMMERSION_MARKER) {
                return;
            }
            if !first_user.content.is_empty() {
                first_user.content.push_str("\n\n");
            }
            first_user.content.push_str(ROLE_IMMERSION_DIRECTIVE);
        }
        None => {
            if user_message.contains(ROLE_IMMERSION_MARKER) {
                return;
            }
            if !user_message.is_empty() {
                user_message.push_str("\n\n");
            }
            user_message.push_str(ROLE_IMMERSION_DIRECTIVE);
        }
    }
}
