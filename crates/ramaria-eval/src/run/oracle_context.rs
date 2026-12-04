//! crates/ramaria-eval/src/run/oracle_context.rs - Ramaria 评测压缩层 oracle 上下文
//!
//! 设计特点:
//! - 只读：不写库、不封存、不触碰检索器，条件间互不污染
//! - 只取 gold 消息覆盖到的 L1：上下文即压缩层上界，召回质量不参与
//! - 索引按工作库路径 + 人格缓存，同一进程内跨条件与跨题复用，严格模式各库各建一次
//! - 四档口径共用 gold→L1→消息区间链路：摘要、摘要 + 证据、区间原文（限长 / 不限长）
//! - 原文只在命中区间所属会话上按需加载，同一会话只读一次
//! - 空 gold 返回空串：预置上下文存在即跳过召回，注入为空

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ramaria_core::error::RamariaResult;
use ramaria_core::text::truncate_chars_bare;
use ramaria_core::types::MessageRole;
use ramaria_service::{Engine, L1MemoryView, SessionMessagesRequest};
use uuid::Uuid;

use super::context;

#[cfg(test)]
mod tests;

/// 每条摘要最多注入的证据条数。
const EVIDENCE_LIMIT: usize = 2;

/// 单条证据的最大字符数（超出按字符截断）。
const EVIDENCE_MAX_CHARS: usize = 60;

/// oracle 预置上下文的渲染口径。
///
/// 字段约定:
/// - `L1`: gold 覆盖到的 L1 摘要；
/// - `L1Evidence`: 摘要后追加 1–2 条证据线索；
/// - `Raw`: gold 覆盖到的 L1 区间原文。
///
/// 说明: 三档共用同一字符预算语义——从最早的命中条目开始整条丢弃，至少保留一条。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OracleMode {
    /// gold L1 摘要
    L1 {
        /// 字符预算（含头部与编号）
        budget_chars: usize,
    },
    /// gold L1 摘要 + 证据线索
    L1Evidence {
        /// 字符预算（含头部与编号）
        budget_chars: usize,
    },
    /// gold L1 区间原文
    Raw {
        /// 字符预算（含头部与编号；`usize::MAX` 表示不设上限）
        budget_chars: usize,
    },
}

// =========================================================
// 索引
// =========================================================

/// 人格的 L1 → 消息索引。
///
/// 字段约定:
/// - `views`: 该人格全部 L1 摘要（采集顺序，渲染不依赖它排序）；
/// - `message_to_l1`: 消息 id → 覆盖该消息的 L1 下标集合；
/// - `l1_messages`: 每条 L1 的区间消息 id（按会话时间序）。
#[derive(Debug)]
struct OracleIndex {
    views: Vec<L1MemoryView>,
    message_to_l1: HashMap<String, Vec<usize>>,
    l1_messages: Vec<Vec<String>>,
}

impl OracleIndex {
    /// 读取人格全部 L1 并展开消息区间。
    ///
    /// 说明: 单个 L1 展开失败按无覆盖处理（与服务层软引用容错口径一致）。
    async fn build(engine: &Engine, persona_uid: &str) -> RamariaResult<Self> {
        let views = context::collect_l1(engine, persona_uid).await?;
        let mut message_to_l1: HashMap<String, Vec<usize>> = HashMap::new();
        let mut l1_messages: Vec<Vec<String>> = Vec::with_capacity(views.len());
        for (index, view) in views.iter().enumerate() {
            let messages = engine
                .memory_unit_sources("l1", &view.id.to_string())
                .await?;
            for message in &messages {
                message_to_l1
                    .entry(message.clone())
                    .or_default()
                    .push(index);
            }
            l1_messages.push(messages);
        }
        Ok(Self {
            views,
            message_to_l1,
            l1_messages,
        })
    }

    /// gold 消息覆盖到的 L1 下标，按发生时间升序。
    fn hit_indexes(&self, gold: &[String]) -> Vec<usize> {
        let mut hits: BTreeSet<usize> = BTreeSet::new();
        for message in gold {
            if let Some(indexes) = self.message_to_l1.get(message) {
                hits.extend(indexes.iter().copied());
            }
        }
        let mut ordered: Vec<usize> = hits.into_iter().collect();
        ordered.sort_by_key(|index| {
            let view = &self.views[*index];
            (view.occurred_at, view.created_at, view.id)
        });
        ordered
    }

    /// gold 覆盖到的 L1 按时间升序渲染为摘要。
    fn render_l1(&self, hits: &[usize], budget_chars: usize) -> String {
        let views: Vec<L1MemoryView> = hits
            .iter()
            .map(|index| self.views[*index].clone())
            .collect();
        context::render(&views, budget_chars)
    }

    /// gold 覆盖到的 L1 按时间升序渲染为「摘要 + 证据」。
    ///
    /// 说明: 无证据的条目与纯摘要口径逐字符一致；有证据时每条摘要后追加
    /// 1–2 条证据行，证据段独立计数、不并入摘要行。
    fn render_l1_evidence(&self, hits: &[usize], budget_chars: usize) -> String {
        let blocks: Vec<String> = hits
            .iter()
            .map(|index| {
                let view = &self.views[*index];
                let mut block = format!("(L1) {}", view.summary.trim());
                for note in view
                    .evidence_notes
                    .iter()
                    .filter(|note| !note.text.trim().is_empty())
                    .take(EVIDENCE_LIMIT)
                {
                    let text = truncate_chars_bare(note.text.trim(), EVIDENCE_MAX_CHARS);
                    block.push_str("\n   证据：");
                    block.push_str(&text);
                }
                block
            })
            .collect();
        assemble(blocks, budget_chars)
    }

    /// gold 覆盖到的 L1 区间原文按时间升序渲染。
    ///
    /// 说明:
    /// - 每个 L1 区间为一个单元，单元内按消息时间序渲染「角色：正文」；
    /// - 区间内取不到消息文本时跳过该单元；
    /// - 全部单元为空时返回空串。
    fn render_raw(
        &self,
        hits: &[usize],
        sessions: &HashMap<(PathBuf, Uuid), Arc<HashMap<String, RawMessage>>>,
        db: &Path,
        budget_chars: usize,
    ) -> String {
        let blocks: Vec<String> = hits
            .iter()
            .filter_map(|index| {
                let view = &self.views[*index];
                let lines = sessions.get(&(db.to_path_buf(), view.session_id))?;
                let mut block = String::from("(原文)");
                let mut rendered = 0usize;
                for message in &self.l1_messages[*index] {
                    let Some(line) = lines.get(message) else {
                        continue;
                    };
                    if line.content.trim().is_empty() {
                        continue;
                    }
                    block.push('\n');
                    block.push_str(role_label(line.role));
                    block.push('：');
                    block.push_str(line.content.trim());
                    rendered += 1;
                }
                (rendered > 0).then_some(block)
            })
            .collect();
        if blocks.is_empty() {
            return String::new();
        }
        assemble(blocks, budget_chars)
    }
}

/// 会话原文行（角色 + 正文）。
#[derive(Debug, Clone)]
struct RawMessage {
    role: MessageRole,
    content: String,
}

/// 消息角色 → 渲染前缀。
fn role_label(role: MessageRole) -> &'static str {
    match role {
        MessageRole::User => "用户",
        MessageRole::Assistant => "助手",
        MessageRole::System => "系统",
        MessageRole::Tool => "工具",
        _ => "其它",
    }
}

/// 按预算装配单元块：从最早开始整条丢弃，至少保留一条，编号在裁剪后重排。
fn assemble(blocks: Vec<String>, budget_chars: usize) -> String {
    if blocks.is_empty() {
        return String::new();
    }
    let prefix_chars = |index: usize| format!("{}. ", index + 1).chars().count();
    let mut total = context::HEADER.chars().count()
        + 1
        + blocks
            .iter()
            .enumerate()
            .map(|(index, block)| prefix_chars(index) + block.chars().count() + 1)
            .sum::<usize>();

    let mut start = 0usize;
    while start + 1 < blocks.len() && total > budget_chars {
        total -= prefix_chars(start) + blocks[start].chars().count() + 1;
        start += 1;
    }

    let mut output = String::from(context::HEADER);
    for (index, block) in blocks[start..].iter().enumerate() {
        output.push('\n');
        output.push_str(&format!("{}. {block}", index + 1));
    }
    output
}

// =========================================================
// 缓存
// =========================================================

/// 按「工作库路径 + 人格」缓存的 L1 索引，与按「工作库路径 + 会话」缓存的原文行。
///
/// 说明: 工作库在条件生命周期内只读，索引与原文都建一次即可跨题复用；
/// 严格模式下每个条件一份库，缓存键自然分开。
#[derive(Debug, Default)]
pub(super) struct OracleCache {
    indexes: HashMap<(PathBuf, String), Arc<OracleIndex>>,
    sessions: HashMap<(PathBuf, Uuid), Arc<HashMap<String, RawMessage>>>,
}

impl OracleCache {
    /// 装配一条题的预置上下文。
    ///
    /// 参数:
    /// - `engine`: 条件引擎（只读使用）；
    /// - `db`: 该条件工作库路径，缓存键的一半；
    /// - `persona_uid`: 目标人格；
    /// - `gold`: gold 消息 id；
    /// - `mode`: 渲染口径与字符预算。
    ///
    /// 返回:
    /// - 渲染文本；空 gold 或无命中返回空串。
    /// - 读取失败返回存储错误。
    pub(super) async fn context(
        &mut self,
        engine: &Engine,
        db: &Path,
        persona_uid: &str,
        gold: &[String],
        mode: OracleMode,
    ) -> RamariaResult<String> {
        if gold.is_empty() {
            return Ok(String::new());
        }
        let index = self.index(engine, db, persona_uid).await?;
        let hits = index.hit_indexes(gold);
        if hits.is_empty() {
            return Ok(String::new());
        }
        match mode {
            OracleMode::L1 { budget_chars } => Ok(index.render_l1(&hits, budget_chars)),
            OracleMode::L1Evidence { budget_chars } => {
                Ok(index.render_l1_evidence(&hits, budget_chars))
            }
            OracleMode::Raw { budget_chars } => {
                let sessions: BTreeSet<Uuid> = hits
                    .iter()
                    .map(|position| index.views[*position].session_id)
                    .collect();
                self.load_sessions(engine, db, &sessions).await?;
                Ok(index.render_raw(&hits, &self.sessions, db, budget_chars))
            }
        }
    }

    /// 取索引（缺失时构建并缓存）。
    async fn index(
        &mut self,
        engine: &Engine,
        db: &Path,
        persona_uid: &str,
    ) -> RamariaResult<Arc<OracleIndex>> {
        let key = (db.to_path_buf(), persona_uid.to_string());
        if let Some(index) = self.indexes.get(&key) {
            return Ok(index.clone());
        }
        let index = Arc::new(OracleIndex::build(engine, persona_uid).await?);
        self.indexes.insert(key, index.clone());
        Ok(index)
    }

    /// 按需加载命中区间所属会话的原文行。
    async fn load_sessions(
        &mut self,
        engine: &Engine,
        db: &Path,
        sessions: &BTreeSet<Uuid>,
    ) -> RamariaResult<()> {
        for session_id in sessions {
            let key = (db.to_path_buf(), *session_id);
            if self.sessions.contains_key(&key) {
                continue;
            }
            let view = engine
                .session_messages(SessionMessagesRequest {
                    session_id: *session_id,
                    limit: None,
                    offset: None,
                })
                .await?;
            let mut lines: HashMap<String, RawMessage> =
                HashMap::with_capacity(view.messages.len());
            for message in view.messages {
                lines.insert(
                    message.id.to_string(),
                    RawMessage {
                        role: message.role,
                        content: message.content,
                    },
                );
            }
            self.sessions.insert(key, Arc::new(lines));
        }
        Ok(())
    }
}
