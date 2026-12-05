//! crates/ramaria-memory/src/l1/summarizer/generate.rs - 单块 L1 生成与字段校验
//!
//! 设计特点:
//! - generate_chunk_l1: 单块生成（对话格式化 / LLM 调用 / JSON 解析 / 字段校验）。
//! - 解析失败修复: JSON 解析失败时按修复提示词重发一次；LLM 调用失败不重试。
//! - write_back_keywords: 关键词写回 keyword_pool 词池与别名（失败非致命）。
//! - parse_summary_json: 三步递进 JSON 解析（直接 → 剥离 think 标签 → 正则提取）。
//! - validate_and_build: 字段校验（五档钳制 / 六选一 / evidence_notes 后处理）。
//! - 隐私红线：LLM 原始响应不落日志，仅记长度；所有可恢复错误转 RamariaError。

use std::collections::HashMap;

use ramaria_core::keyword::{KeywordPoolRow, KeywordToken};
use ramaria_core::traits::ChatRequest;
use ramaria_core::{MemoryL1, RamariaError, RamariaResult};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::keyword::alias::is_similar_keyword;
use crate::l1::prompt::{KEYWORD_INJECT_LIMIT, KEYWORD_INJECT_THRESHOLD, build_l1_prompt};
use crate::utils;
use crate::utt::UttChunk;

use super::helpers::{
    format_messages, parse_keywords, validate_continuation, validate_evidence_notes,
};
use super::pipeline::L1Summarizer;
use super::types::L1SummaryResponse;

impl<'a> L1Summarizer<'a> {
    // =========================================================
    // 内部方法
    // =========================================================

    /// 将消息列表格式化为对话文本。
    ///
    /// 格式:
    /// - User 消息: `用户：{content}`
    /// - Assistant 消息: `助手：{content}`
    /// - System/Tool 消息: 跳过（不参与摘要）
    ///
    /// 参数:
    /// - `descriptions`: 附件描述映射（`[图片#{hash}]` → 描述；空映射时零变化）。
    /// - `projection`: 投影目标人格（Some 时按「目标相对投影」判定角色并渲染发言人）。
    fn format_conversation(
        &self,
        messages: &[ramaria_core::types::Message],
        descriptions: &HashMap<String, String>,
        projection: Option<&str>,
    ) -> String {
        format_messages(
            messages,
            &self.config.user_prefix,
            &self.config.assistant_prefix,
            descriptions,
            projection,
        )
    }

    /// 为单个话语块生成 L1（LLM 调用 + 解析 + 校验，不写库）。
    ///
    /// v1.5 B2：块 N 生成时注入上一块上文（`prior_context`），输出含 continuation。
    ///
    /// 参数:
    /// - `session_id`: 来源 session。
    /// - `chunk`: 当前块（其消息为对话原文）。
    /// - `prior_context`: 上一块的上文文本（None = 无上一块，v1.4 独立摘要路径）。
    /// - `descriptions`: 附件描述映射（对话格式化时渲染图片占位符）。
    /// - `projection`: 投影目标人格（Some 时本行摘要归属该目标，逐行角色重投影）。
    ///
    /// 返回:
    /// - 校验后的 `(MemoryL1, 关键词列表)`（尚未写入存储，由调用方统一写库）。
    pub(super) async fn generate_chunk_l1(
        &self,
        session_id: Uuid,
        chunk: &UttChunk,
        prior_context: Option<&str>,
        descriptions: &HashMap<String, String>,
        projection: Option<&str>,
    ) -> RamariaResult<(MemoryL1, Vec<KeywordToken>)> {
        // 1. 格式化当前块对话文本
        let conversation = self.format_conversation(&chunk.messages, descriptions, projection);

        // 2. 获取关键词候选
        let keyword_candidates = self.get_keyword_candidates().await;

        // 3. 构建 prompt（含上文注入时使用上下文感知模板）
        let prompt = build_l1_prompt(&conversation, keyword_candidates.as_deref(), prior_context);

        // 4. 调用 LLM（prompt 保留到解析失败时构建修复重试请求）
        let request_id = Uuid::new_v4();
        let llm_request = ChatRequest {
            system_prompt: String::new(),
            memory_context: None,
            history: vec![],
            user_message: prompt.clone(),
            temperature: self.config.temperature,
            max_tokens: self.config.max_tokens,
            request_id,
            template_version: crate::prompt::PROMPT_TEMPLATE_VERSION.to_string(),
            enable_thinking: None,
        };

        let raw_response = self.llm.chat(&llm_request).await.map_err(|e| {
            warn!(%session_id, %request_id, block_msg_count = chunk.msg_count, error=%e, "L1 块 LLM 调用失败");
            RamariaError::llm(format!(
                "session {session_id} L1 摘要生成 LLM 调用失败: {e}"
            ))
        })?;

        debug!(%session_id, %request_id, "LLM 返回 {} 字符", raw_response.len());

        // 5. 解析 JSON（仅解析失败时追加修复要求重试一次）
        let parsed = match self.parse_summary_json(&raw_response) {
            Ok(parsed) => parsed,
            Err(first_error) => {
                self.repair_parse_summary(
                    session_id,
                    request_id,
                    &prompt,
                    raw_response.chars().count(),
                    first_error,
                )
                .await?
            }
        };

        // 6. 校验并修正字段
        // occurred_at = 块内最早消息时间（splitter 已按 created_at 排序，取 min 对乱序输入仍正确）
        let occurred_at = chunk.messages.iter().map(|m| m.created_at).min();
        let (mut l1, keywords) = Self::validate_and_build(&parsed, session_id, occurred_at);

        // 注入 config 中的上下文字段
        // 投影模式：本行摘要归属投影目标（每行独立生成，persona 已定向）；
        // 非投影保持 config 现值（本地 / 导入路径行为不变）
        l1.persona_uid = projection
            .map(str::to_string)
            .or_else(|| self.config.persona_uid.clone());
        let entities = normalize_entities(parsed.entities.as_ref());
        l1.context_json =
            merge_context_entities(self.config.context_json.as_deref(), entities.as_ref());
        // 优先使用 LLM 输出的 situation_strength，缺失时回退 config 默认值
        l1.situation_strength = parsed
            .situation_strength
            .or(self.config.situation_strength)
            .or(Some(3)); // 最终默认值：中性情境

        // 7. continuation 校验（三选一；无上一块时强制 None——即使 LLM 输出）
        l1.continuation = if prior_context.is_some() {
            validate_continuation(parsed.continuation.as_deref(), session_id)
        } else {
            None
        };

        // 区间元数据：块内首/末消息 id。整会话、utt 分块、渐进分段与投影/分发行
        // 都经由本入口生成，下游克隆自动继承同一区间。
        l1.start_msg_id = Some(chunk.start_msg_id);
        l1.end_msg_id = Some(chunk.end_msg_id);

        debug!(
            %session_id,
            block_msg_count = chunk.msg_count,
            continuation = ?l1.continuation,
            has_prior = prior_context.is_some(),
            "L1 块校验完成"
        );

        // 返回（不写库），关键词随调用方统一处理
        Ok((l1, keywords))
    }

    /// 写回关键词词典（每块成功后调用，失败记 warn 不阻塞）。
    ///
    /// 判定（逐词独立，批内不去重——与 LLM 输出词列表口径一致）:
    /// - 词条已存在于词池（任意状态）→ 递增使用计数，状态不变；
    /// - 未命中但与某既有规范词字面相似 → 以 `pending` 登记为待确认别名
    ///   （建议指向使用量最高的相似规范词）；登记失败回退直接写规范词（不丢词）；
    /// - 未命中且不相似 → 直接写规范词。
    ///
    /// 参数:
    /// - `session_id`: 来源 session（日志用）。
    /// - `keywords`: LLM 输出的关键词 token 列表。
    /// - `pool_rows`: 词池快照（调用方在写库前读取一次）；为空表示读取失败，
    ///   全部按"未命中且不相似"处理（降级为直接写规范词）。
    ///
    /// 降级:
    /// - 单条写入失败只记 warn 继续（非致命），不阻塞后续词条。
    pub(super) async fn write_back_keywords(
        &self,
        session_id: Uuid,
        keywords: &[KeywordToken],
        pool_rows: &[KeywordPoolRow],
    ) {
        // 规范词候选按 use_count 降序稳定排序（同分保持传入顺序），
        // 相似命中时取使用量最高的规范词作为 pending 建议指向（确定性）。
        let mut canonicals: Vec<&KeywordPoolRow> = pool_rows
            .iter()
            .filter(|row| is_canonical_row(row))
            .collect();
        canonicals.sort_by_key(|row| std::cmp::Reverse(row.use_count));

        let mut existed = 0usize;
        let mut pending_written = 0usize;
        let mut canonical_written = 0usize;

        for kw_token in keywords {
            let text = kw_token.as_str();

            if pool_rows.iter().any(|row| row.keyword == text) {
                // 分支 1：词条已在词池（任意状态）→ 递增计数，状态不变
                match self.storage.upsert_keyword(text).await {
                    Ok(()) => existed += 1,
                    Err(e) => {
                        warn!(%session_id, keyword=%kw_token, error=%e, "关键词写回失败（非致命）");
                    }
                }
            } else if let Some(row) = canonicals
                .iter()
                .find(|row| is_similar_keyword(text, &row.keyword))
            {
                // 分支 2：未命中但与既有规范词相似 → 登记待确认别名
                match self.storage.upsert_pending_alias(text, row.rowid, 1).await {
                    Ok(_) => pending_written += 1,
                    Err(e) => {
                        warn!(%session_id, error=%e, "待确认别名登记失败，回退写规范词（非致命）");
                        match self.storage.upsert_keyword(text).await {
                            Ok(()) => canonical_written += 1,
                            Err(e) => {
                                warn!(%session_id, error=%e, "关键词写回失败（非致命）");
                            }
                        }
                    }
                }
            } else {
                // 分支 3：未命中且不相似 → 直接写规范词
                match self.storage.upsert_keyword(text).await {
                    Ok(()) => canonical_written += 1,
                    Err(e) => {
                        warn!(%session_id, keyword=%kw_token, error=%e, "关键词写回失败（非致命）");
                    }
                }
            }
        }

        debug!(
            %session_id,
            existed,
            pending_written,
            canonical_written,
            "关键词写回完成"
        );
    }

    /// 获取关键词候选字符串。
    ///
    /// 策略:
    /// - 词典 ≤ 100 条: 全部返回
    /// - 词典 > 100 条: 仅返回前 50 条（已按 use_count 降序排列）
    /// - 词典为空: 返回 None
    async fn get_keyword_candidates(&self) -> Option<String> {
        let keywords = match self.storage.list_keywords().await {
            Ok(kws) => kws,
            Err(e) => {
                warn!(error=%e, "读取 keyword_pool 失败，跳过关键词注入");
                return None;
            }
        };

        if keywords.is_empty() {
            return None;
        }

        let selected = if keywords.len() <= KEYWORD_INJECT_THRESHOLD {
            keywords
        } else {
            keywords
                .into_iter()
                .take(KEYWORD_INJECT_LIMIT)
                .collect::<Vec<_>>()
        };

        Some(selected.join(", "))
    }

    /// 三步递进 JSON 解析。
    ///
    /// 步骤:
    /// 1. 直接 `serde_json::from_str`
    /// 2. 剥离 `<think>...</think>` 标签后重试
    /// 3. 正则提取首对 `{...}` 后解析
    ///
    /// 全部失败返回 Validation 错误（隐私红线：不包含原始响应内容，仅记长度供诊断）。
    fn parse_summary_json(&self, raw: &str) -> RamariaResult<L1SummaryResponse> {
        // 步骤 1: 直接解析
        if let Ok(parsed) = serde_json::from_str::<L1SummaryResponse>(raw) {
            return Ok(parsed);
        }

        // 步骤 2: 剥离 think 标签
        let stripped = utils::strip_thinking(raw);
        if stripped != raw {
            if let Ok(parsed) = serde_json::from_str::<L1SummaryResponse>(&stripped) {
                debug!("剥离 think 标签后解析成功");
                return Ok(parsed);
            }
        }

        // 步骤 3: 正则提取首对花括号
        if let Some(parsed) = utils::extract_first_json_object(raw)
            .and_then(|json_segment| serde_json::from_str::<L1SummaryResponse>(&json_segment).ok())
        {
            debug!("正则提取 JSON 对象后解析成功");
            return Ok(parsed);
        }

        // 步骤 4: 修复不匹配的右括号后重新提取
        if let Some(repaired) = utils::repair_unbalanced_braces(raw) {
            if let Some(parsed) =
                utils::extract_first_json_object(&repaired).and_then(|json_segment| {
                    serde_json::from_str::<L1SummaryResponse>(&json_segment).ok()
                })
            {
                debug!("修复括号后解析成功");
                return Ok(parsed);
            }
        }

        // 步骤 5: 按字段名降级抽取（容忍缺逗号 / 尾随逗号 / 多余括号）
        if let Some(parsed) = recover_summary_fields(raw) {
            debug!("按字段降级抽取后解析成功");
            return Ok(parsed);
        }

        // 全部失败
        // 隐私红线：LLM 原始响应不落日志，仅记录长度供诊断
        warn!(
            response_len = raw.chars().count(),
            "L1 摘要 JSON 解析全部失败（可能因 max_tokens 输出预算不足被截断）"
        );
        Err(RamariaError::validation(format!(
            "L1 摘要 JSON 解析失败，原始响应 {} 字符（不记录原文，防隐私泄漏）\
             （若响应不完整，可能是 max_tokens 输出预算不足导致截断）",
            raw.chars().count()
        )))
    }

    /// 校验 LLM 返回字段并构建 MemoryL1。
    ///
    /// 校验规则（与 Python v0.x 对齐）:
    /// - `summary`: 必填，为空时填降级文本
    /// - `time_period`: 严格六选一，非法值置 None
    /// - `atmosphere`: 四字以内，超长截断
    /// - `valence`: 五档钳制到最近的合法值
    /// - `salience`: 五档钳制到最近的合法值
    /// - `evidence_notes`: 新增，后处理校验（非空数组 + 每条 ≥ 5 字符），
    ///   校验失败不阻塞 L1 生成，降级为空数组并记 warn 日志
    ///
    /// 参数:
    /// - `parsed`: LLM 输出解析结果。
    /// - `session_id`: 来源 session。
    /// - `occurred_at`: 块内最早消息时间（发生时间，Unix 毫秒）。
    ///
    /// 返回:
    /// - (MemoryL1, KeywordToken 列表)
    pub(super) fn validate_and_build(
        parsed: &L1SummaryResponse,
        session_id: Uuid,
        occurred_at: Option<i64>,
    ) -> (MemoryL1, Vec<KeywordToken>) {
        // summary: 必填降级
        let summary = parsed.summary.as_deref().unwrap_or("").trim().to_string();
        let summary = if summary.is_empty() {
            warn!(%session_id, "LLM 返回空 summary，使用降级文本");
            "（摘要生成失败，内容为空）".to_string()
        } else {
            summary
        };

        // keywords: 容许为空，拆分为列表
        let (keywords_str, keywords_list) = parse_keywords(parsed.keywords.as_deref());

        // time_period: 严格六选一
        let time_period = parsed
            .time_period
            .as_deref()
            .map(|s| s.trim().to_string())
            .filter(|s| {
                const VALID: &[&str] = &["清晨", "上午", "下午", "傍晚", "夜间", "深夜"];
                let ok = VALID.contains(&s.as_str());
                if !ok {
                    warn!(%session_id, time_period=%s, "非法的 time_period 值，置为 None");
                }
                ok
            });

        // atmosphere: 四字以内
        let atmosphere = parsed
            .atmosphere
            .as_deref()
            .map(|s| s.trim().to_string())
            .map(|s| {
                let truncated = ramaria_core::text::truncate_chars_bare(&s, 4);
                if truncated.len() != s.chars().count() {
                    debug!(%session_id, original=%s, truncated=%truncated, "atmosphere 超长截断");
                }
                truncated
            });

        // valence: 五档钳制
        let valence = utils::clamp_valence(parsed.valence.unwrap_or(0.0));
        if (valence - parsed.valence.unwrap_or(0.0)).abs() > f64::EPSILON {
            debug!(
                %session_id,
                original = parsed.valence.unwrap_or(0.0),
                clamped = valence,
                "valence 钳制到合法档位"
            );
        }

        // salience: 五档钳制
        let salience = utils::clamp_salience(parsed.salience.unwrap_or(0.5));
        if (salience - parsed.salience.unwrap_or(0.5)).abs() > f64::EPSILON {
            debug!(
                %session_id,
                original = parsed.salience.unwrap_or(0.5),
                clamped = salience,
                "salience 钳制到合法档位"
            );
        }

        // evidence_notes: 后处理校验
        // 规则：非空数组 + 每条 trim 后 ≥ 5 字符
        // 校验失败不阻塞 L1 生成，降级为空数组并记 warn 日志
        let evidence_notes = validate_evidence_notes(parsed.evidence_notes.clone(), session_id);

        // continuation: 三选一校验（v1.5 B2），非法值置 None 不阻塞
        let continuation = validate_continuation(parsed.continuation.as_deref(), session_id);

        let l1 = MemoryL1 {
            id: ramaria_core::types::new_id(),
            session_id,
            start_msg_id: None,
            end_msg_id: None,
            summary,
            keywords: keywords_str,
            time_period,
            atmosphere,
            valence,
            salience,
            absorbed: false,
            created_at: ramaria_core::types::now_ms(),
            occurred_at,
            last_accessed_at: None,
            persona_uid: None,        // 由调用方在 construct 阶段通过 config 注入
            context_json: None,       // 由调用方在 construct 阶段通过 config 注入
            situation_strength: None, // 由 LLM 输出或 config 注入
            evidence_notes: Some(evidence_notes), // 始终为 Some(vec![])，存储层存为 JSON 数组
            continuation,
        };

        (l1, keywords_list)
    }
}

// =========================================================
// 实体槽位
// =========================================================

/// 单类实体最多写入的条数（防御模型输出超长列表）。
const ENTITY_ITEMS_PER_CATEGORY: usize = 20;

/// 单条实体最多保留的字符数。
const ENTITY_ITEM_MAX_CHARS: usize = 40;

/// 归一后的实体槽位。
///
/// 字段约定:
/// - `persons` / `works` / `numbers`: 去空白、去重后的实体名，保持模型输出顺序；
/// - 三类全空视为未生成，按现行 `context_json` 格式回退。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EntitySlots {
    persons: Vec<String>,
    works: Vec<String>,
    numbers: Vec<String>,
}

impl EntitySlots {
    /// 三类均为空。
    fn is_empty(&self) -> bool {
        self.persons.is_empty() && self.works.is_empty() && self.numbers.is_empty()
    }
}

/// 宽容归一模型返回的实体对象。
///
/// 参数:
/// - `value`: `entities` 字段的原始 JSON 值。
///
/// 返回:
/// - 对象且至少一类有有效字符串时返回归一结果；
/// - 非对象、分类非数组或三类全空返回 `None`（回退现行格式）。
fn normalize_entities(value: Option<&serde_json::Value>) -> Option<EntitySlots> {
    let object = value?.as_object()?;
    let mut slots = EntitySlots::default();
    for (key, target) in [
        ("persons", &mut slots.persons),
        ("works", &mut slots.works),
        ("numbers", &mut slots.numbers),
    ] {
        let Some(items) = object.get(key).and_then(serde_json::Value::as_array) else {
            continue;
        };
        for item in items {
            let Some(text) = item.as_str() else {
                continue;
            };
            let text = ramaria_core::text::truncate_chars_bare(text.trim(), ENTITY_ITEM_MAX_CHARS);
            if text.is_empty() || target.iter().any(|existing| existing == &text) {
                continue;
            }
            if target.len() >= ENTITY_ITEMS_PER_CATEGORY {
                break;
            }
            target.push(text);
        }
    }
    (!slots.is_empty()).then_some(slots)
}

/// 把实体槽位合并进既有 `context_json`。
///
/// 参数:
/// - `base`: 构造阶段注入的分组上下文（`{"chat_partners": [...]}`，可为 None）；
/// - `entities`: 归一后的实体槽位；None 表示模型未返回有效实体。
///
/// 返回:
/// - 未返回实体时原样返回 `base`；
/// - 基线 JSON 非法或不是对象时原样返回 `base`（不猜测、不重建）；
/// - 其余情况在保留原有键的前提下写入 `entities` 分类对象。
fn merge_context_entities(base: Option<&str>, entities: Option<&EntitySlots>) -> Option<String> {
    let Some(slots) = entities else {
        return base.map(str::to_string);
    };
    let mut root = match base {
        None => serde_json::Map::new(),
        Some(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => return Some(text.to_string()),
        },
    };
    let mut payload = serde_json::Map::new();
    for (key, items) in [
        ("persons", &slots.persons),
        ("works", &slots.works),
        ("numbers", &slots.numbers),
    ] {
        let values = items
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect();
        payload.insert(key.to_string(), serde_json::Value::Array(values));
    }
    root.insert("entities".to_string(), serde_json::Value::Object(payload));
    Some(serde_json::Value::Object(root).to_string())
}

// =========================================================
// 写回辅助
// =========================================================

/// 判断词池行是否为持久化的规范词（供 L1 写入侧 pending 建议指向）。
///
/// 条件:
/// - `canonical_id` 为空（规范词自身无指向）且 `alias_status` 为 NULL / "canonical"；
/// - alias / pending 行不作为建议目标——建议指向必须是规范词行。
fn is_canonical_row(row: &KeywordPoolRow) -> bool {
    row.canonical_id.is_none() && matches!(row.alias_status.as_deref(), None | Some("canonical"))
}
// =========================================================
// 字段级降级抽取
// =========================================================

/// 从无法解析的响应中按字段名抽取摘要字段。
///
/// 说明:
/// - 只在严格解析、剥标签、提取对象与括号修复都失败后使用；
/// - 容忍对象间缺逗号、尾随逗号与多余括号，按字段名逐个取值；
/// - 证据线索不做猜测，留空由校验阶段降级；
/// - 抽取不到非空 `summary` 时返回 `None`。
fn recover_summary_fields(raw: &str) -> Option<L1SummaryResponse> {
    let summary = extract_json_string(raw, "summary")?;
    if summary.trim().is_empty() {
        return None;
    }
    Some(L1SummaryResponse {
        summary: Some(summary),
        keywords: extract_json_string(raw, "keywords"),
        time_period: extract_json_string(raw, "time_period"),
        atmosphere: extract_json_string(raw, "atmosphere"),
        valence: extract_json_number(raw, "valence"),
        salience: extract_json_number(raw, "salience"),
        situation_strength: extract_json_number(raw, "situation_strength")
            .and_then(|value| i32::try_from(value as i64).ok()),
        evidence_notes: None,
        entities: None,
        continuation: extract_json_string(raw, "continuation"),
    })
}

/// 按字段名抽取 JSON 字符串值（键名后的冒号与引号必须存在）。
fn extract_json_string(raw: &str, key: &str) -> Option<String> {
    let marker = format!("\"{key}\"");
    let start = raw.find(&marker)? + marker.len();
    let rest = raw[start..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut output = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next()? {
                'n' => output.push('\n'),
                't' => output.push('\t'),
                'r' => output.push('\r'),
                '"' => output.push('"'),
                '\\' => output.push('\\'),
                other => {
                    output.push('\\');
                    output.push(other);
                }
            },
            '"' => return Some(output),
            other => output.push(other),
        }
    }
    None
}

/// 按字段名抽取 JSON 数值（允许数字被引号包裹）。
fn extract_json_number(raw: &str, key: &str) -> Option<f64> {
    let marker = format!("\"{key}\"");
    let start = raw.find(&marker)? + marker.len();
    let rest = raw[start..].trim_start().strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"').unwrap_or(rest);
    let end = rest
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '-' || ch == '+'))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

mod repair;

#[cfg(test)]
mod tests;
