//! crates/ramaria-service/src/types/search.rs - Ramaria 全库记忆搜索用例数据结构
//!
//! 设计特点:
//! - 关键词与语义二选一：同一套请求 / 响应结构，`mode` 声明期望、响应回填实际执行模式
//! - 统一条目：L1 摘要、L2 事件与知识事实按同一字段集合返回，`kind` 区分来源
//! - 分页口径：关键词模式 `total` 为精确总数；语义模式 `total` 为语义候选数
//! - 降级显式：语义不可用回退关键词时 `degraded` 标记原因，不静默改变模式
//! - 只读：不新增写路径，不含原文块与提示词

use serde::{Deserialize, Serialize};

// =========================================================
// 常量
// =========================================================

/// 单页返回条数缺省值。
pub const DEFAULT_SEARCH_LIMIT: u32 = 20;

/// 单页返回条数上限。
pub const MAX_SEARCH_LIMIT: u32 = 50;

/// 搜索关键词的字符数上限。
pub const MAX_SEARCH_QUERY_CHARS: usize = 200;

// =========================================================
// 搜索用例
// =========================================================

/// 搜索模式。
///
/// 状态:
/// - `Keyword`: 三表 SQL 关键词匹配（LIKE，转义通配符）；
/// - `Semantic`: L1 / L2 向量与关键词混合召回（知识事实仍走关键词）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemorySearchMode {
    Keyword,
    Semantic,
}

impl MemorySearchMode {
    /// 模式的稳定字符串标识（入口回显与日志使用）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Keyword => "keyword",
            Self::Semantic => "semantic",
        }
    }
}

/// 全库记忆搜索请求。
///
/// 字段约定:
/// - `query`: 搜索关键词（空白返回空页；超过 [`MAX_SEARCH_QUERY_CHARS`] 报校验错误）；
/// - `persona`: 目标人格（`None` 或空串 = 全库）；
/// - `mode`: 期望模式（语义不可用时实际模式回退为关键词）；
/// - `limit`: 单页条数（缺省 [`DEFAULT_SEARCH_LIMIT`]，钳制到 1..=[`MAX_SEARCH_LIMIT`]）；
/// - `offset`: 分页偏移（从 0 起）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchRequest {
    pub query: String,
    pub persona: Option<String>,
    pub mode: MemorySearchMode,
    pub limit: u32,
    pub offset: u32,
}

/// 搜索命中条目。
///
/// 字段约定:
/// - `kind`: 来源（`l1` / `l2` / `fact`）；
/// - `id`: 来源主键（L1 uuid / L2 十进制 id / fact 十进制 id）；
/// - `title`: 展示标题（L2 事件标题；L1 时段或空串；fact 字段中文名）；
/// - `summary`: 命中正文（L1 / L2 摘要；fact 内容）；
/// - `keywords`: 拆分后的关键词（无关键词为空数组）；
/// - `persona_uid`: 归属人格（无主 L1 为空）；
/// - `occurred_at`: 展示时间（Unix 毫秒：L1 发生时间 / L2 开始时间 / fact 创建时间）；
/// - `score`: 语义融合分（关键词模式为 None）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchItem {
    pub kind: String,
    pub id: String,
    pub title: String,
    pub summary: String,
    pub keywords: Vec<String>,
    pub persona_uid: Option<String>,
    pub occurred_at: i64,
    pub score: Option<f64>,
}

/// 全库记忆搜索响应。
///
/// 字段约定:
/// - `total`: 关键词模式为精确总数；语义模式为语义候选与知识事实命中数之和；
/// - `has_more`: 是否还有下一页（语义模式按两段合并后的总数判断）；
/// - `mode`: 实际执行的模式；
/// - `degraded`: `Some("semantic_unavailable")` 表示语义回退为关键词。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySearchPage {
    pub items: Vec<MemorySearchItem>,
    pub total: usize,
    pub has_more: bool,
    pub mode: MemorySearchMode,
    pub degraded: Option<String>,
}
