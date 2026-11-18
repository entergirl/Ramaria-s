//! crates/ramaria-memory/src/prompt/mod.rs - System Prompt 构建模块
//!
//! 设计特点:
//! - builder.rs: 四层 System Prompt 动态装配（v3.1 §8.2：角色/说话风格/知识/记忆）
//! - layers.rs: 四层注入结构与预算分配器（脉络独立预算 ≤ 30%）
//! - layer_guard.rs: 注入装配前层间证据去重与冲突仲裁（独立开关，默认关闭）
//! - example_selector.rs: Few-shot 示例筛选 (按话题标签/情绪效价/消息长度)
//! - 数据来源: persona_facts + personality_traits + Persona-Aware RAG 检索结果

pub mod builder;
pub mod example_selector;
pub mod layer_guard;
pub mod layers;
pub mod memory_select;

pub use builder::{BuiltPrompt, assemble_prompt_with_memory};
pub use memory_select::{MemorySelection, MemoryUnit, MemoryUnitKind, select_memory_units};

/// Prompt 模板版本常量（缓存失效键组成部分）。
///
/// 约定:
/// - 随 `prompt/builder.rs` / `prompt/layers.rs` 的模板结构或语义变更时递增，
///   格式 `YYYYMMDD-vX.Y.Z`（日期 + 语义版本）。
/// - 参与 LLM 精确缓存 key 构造（`sha256(model_id + template_version + prompt)`），
///   模板变更后旧缓存自动失效，防止跨版本误命中（回归红线：缓存命中不改变输出语义）。
///
/// 修改提醒:
/// - 修改本常量时同步检查 `ramaria-service` / `ramaria-memory` 各 ChatRequest 构造点
///   是否统一引用本常量（不应散落字面量）。
/// - v1.5 M6 递增记录：行为层槽位填充（`render_behavior_block` 渲染 `## 行为规则`
///   小节，模板结构变更）→ 旧缓存自动失效，防跨版本误命中。
/// - v2.0 M5 递增记录：标签压缩/提示优化——builder.rs/layers.rs 样板引导句、
///   占位与默认规则文本精简（能力边界/记忆引用规则等），语义等价但 prompt
///   文本变更 → 旧缓存自动失效，防跨版本误命中。
/// - v2.0 M8 递增记录：新增全局「社交对话基调」约束块（`## 回复规范` 内无条件注入，
///   修正助手腔），prompt 文本变更 → 旧缓存自动失效，防跨版本误命中。
/// - v2.0 提示词改造递增记录：对话主 prompt 重构——身份去助手化、社交对话基调
///   约束化、新增说话锚点、共享规则改写并接线生产路径、行为层参数改程度词、
///   `## 回复规范` 标题黏连修复，prompt 文本变更 → 旧缓存自动失效，防跨版本误命中。
/// - v2.8 递增记录：当前语境块新增近期状态行（最近记忆效价方向，有方向时追加），
///   prompt 文本变更 → 旧缓存自动失效，防跨版本误命中。
/// - v2.9 M6 递增记录：说话方式补「断句」与「先问缘由」约束、回复格式改为分段契约
///   （`||` 分段、不用逗号连缀、不用换行代替）、表达层引导行加格式契约优先级声明，
///   prompt 文本变更 → 旧缓存自动失效，防跨版本误命中。
/// - v2.9 M6 再递增记录：换行禁令收紧（回复中不出现换行、换行不算分条）、长度口径改
///   一般规律（复杂问题说明不受限）、思考指令重写（逐步定分条 + 开口前自检）、
///   风格生成器不再描述标点与分行习惯，prompt 文本变更 → 旧缓存自动失效。
/// - v2.9 递增记录：助手（`Rama`）身份行由写死产品名改为跟随人格注册名
///   （`personas.name`，空白时回退产品名），prompt 文本变更 → 旧缓存自动失效。
pub const PROMPT_TEMPLATE_VERSION: &str = "20261117-v3.2.0";
