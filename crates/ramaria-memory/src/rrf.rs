//! crates/ramaria-memory/src/rrf.rs - Ramaria RRF 多通道融合模块
//!
//! 设计特点:
//! - 实现标准 Reciprocal Rank Fusion (RRF) 融合算法
//! - 统一入口 `rrf_fuse_optional` 支持向量 / BM25 / 图谱 / 关键词镜像任意通道组合
//! - 权重按通道身份取值（向量恒 1.0），不随入参位置变化，避免配置串用
//! - 只对文档实际命中的通道求和：通道缺席与文档未命中都不产生惩罚项
//! - `top_k` 只决定融合后的截断，不参与打分口径
//! - 纯数学模块，零 I/O，不依赖数据库或异步运行时
//!
//! 通道组合说明:
//! - 关键词镜像（KeywordService CompositeIndex）作为可选第四通道参与融合，
//!   其原始分数不对外暴露，仅以 `keyword_weight` 计入 RRF 总分。
//! - `rrf_single_channel` / `rrf_two_channels` / `rrf_fuse` / `rrf_fuse_with_keyword`
//!   为固定通道组合的薄包装，统一委托 `rrf_fuse_optional` 执行融合。

use std::collections::HashMap;

// =========================================================
// 数据类型
// =========================================================

/// 单个检索通道的排序结果。
///
/// 职责:
/// - 封装某通道返回的有序文档列表。
/// - 每个文档以 (id, raw_score) 形式表示，按相关性降序排列。
///
/// 字段约定:
/// - `results`: 按该通道相关性降序排列的文档，排序位置即为其 rank。
/// - `id` 应为跨通道可比的唯一标识 (如记忆的 UUID 或 database id)。
#[derive(Debug, Clone)]
pub struct ChannelResult<I: Clone + std::hash::Hash + Eq> {
    /// 该通道的排序文档列表，索引 0 为 rank=1
    pub results: Vec<(I, f64)>,
}

/// RRF 融合配置。
///
/// 职责:
/// - 集中管理 RRF 融合的全部参数。
///
/// 字段约定:
/// - `k`: RRF 平滑系数，防止高 rank 的分数被过度惩罚。标准取值 60。
/// - `bm25_weight`: BM25 通道相对于向量通道的权重，默认 1.0。
/// - `graph_weight`: 图谱通道相对于向量通道的权重，默认 0.8。
/// - `keyword_weight`: 关键词镜像通道相对于向量通道的权重，默认 1.0。
/// - `top_k`: 融合后返回的最大文档数。
#[derive(Debug, Clone)]
pub struct RrfConfig {
    /// RRF 平滑系数 k (默认 60)
    pub k: f64,
    /// BM25 通道权重
    pub bm25_weight: f64,
    /// 图谱通道权重
    pub graph_weight: f64,
    /// 关键词镜像通道权重
    pub keyword_weight: f64,
    /// 融合后返回的最大结果条数
    pub top_k: usize,
}

impl Default for RrfConfig {
    fn default() -> Self {
        Self {
            k: 60.0,
            bm25_weight: 1.0,
            graph_weight: 0.8,
            keyword_weight: 1.0,
            top_k: 5,
        }
    }
}

/// RRF 融合后的单条结果。
///
/// 职责:
/// - 封装融合后的一条文档及其在各通道中的原始分数。
///
/// 字段约定:
/// - `doc_id`: 文档唯一标识。
/// - `rrf_score`: 融合后的 RRF 总分数。
/// - `vector_raw_score`: 在向量通道中的原始相关度分数。None 表示不出现在该通道。
/// - `bm25_raw_score`: 在 BM25 通道中的原始相关度分数。None 表示不出现在该通道。
/// - `graph_raw_score`: 在图谱通道中的原始相关度分数。None 表示不出现在该通道。
#[derive(Debug, Clone)]
pub struct FusedResult<I> {
    /// 文档标识
    pub doc_id: I,
    /// RRF 融合分数
    pub rrf_score: f64,
    /// 向量通道原始相关度分数
    pub vector_raw_score: Option<f64>,
    /// BM25 通道原始相关度分数
    pub bm25_raw_score: Option<f64>,
    /// 图谱通道原始相关度分数
    pub graph_raw_score: Option<f64>,
}

/// 四通道可选结果集合（按通道身份固定，权重不随调用位置变化）。
///
/// 说明:
/// - 通道缺席（None）→ 该项不参与融合（不加分，也不产生惩罚项）；
/// - 通道存在但文档未命中 → 该项记 0 贡献（同样不产生惩罚项）；
/// - 权重按身份取值：向量恒 1.0、BM25 取 `config.bm25_weight`、
///   图谱取 `config.graph_weight`、关键词镜像取 `config.keyword_weight`。
///
/// 字段约定:
/// - 各字段为对应通道的排序结果；None 表示该通道缺席。
pub struct OptionalChannels<'a, I: Clone + std::hash::Hash + Eq> {
    /// 向量通道结果
    pub vector: Option<&'a ChannelResult<I>>,
    /// BM25 通道结果
    pub bm25: Option<&'a ChannelResult<I>>,
    /// 图谱通道结果
    pub graph: Option<&'a ChannelResult<I>>,
    /// 关键词镜像通道结果
    pub keyword: Option<&'a ChannelResult<I>>,
}

// =========================================================
// 核心融合函数
// =========================================================

/// 对任意通道组合执行 RRF 融合（单/双/三/四通道统一入口）。
///
/// 说明:
/// - 公式: `RRF_score = Σ_c weight_c / (k + rank_c)`，只对文档**实际命中**的通道求和；
///   通道整体缺席或文档未命中该通道时该项记 0 贡献，不引入惩罚排名；
/// - `top_k` 只决定融合结果的截断，不改变任何文档的分数或相对次序；
/// - 原始分数按通道身份写入 `FusedResult` 的对应字段（关键词镜像不对外暴露原始分数）。
///
/// 参数:
/// - `channels`: 按通道身份组织的可选结果集合，权重与入参位置无关。
/// - `config`: RRF 融合配置。
///
/// 返回:
/// - 按 RRF 分数降序排列的融合结果，最多 `config.top_k` 条。
pub fn rrf_fuse_optional<I: Clone + std::hash::Hash + Eq + std::fmt::Debug>(
    channels: &OptionalChannels<'_, I>,
    config: &RrfConfig,
) -> Vec<FusedResult<I>> {
    // 各通道排名映射：doc_id → (rank, raw_score)；缺席通道映射为 None
    let vector_ranks: Option<HashMap<&I, (f64, f64)>> = channels.vector.map(channel_rank_map);
    let bm25_ranks: Option<HashMap<&I, (f64, f64)>> = channels.bm25.map(channel_rank_map);
    let graph_ranks: Option<HashMap<&I, (f64, f64)>> = channels.graph.map(channel_rank_map);
    let keyword_ranks: Option<HashMap<&I, (f64, f64)>> = channels.keyword.map(channel_rank_map);

    // 收集所有出现的文档 ID（去重，保持首次出现顺序：vector → bm25 → graph → keyword）
    let mut seen = std::collections::HashSet::new();
    let mut all_ids: Vec<&I> = Vec::new();
    for ch in [
        channels.vector,
        channels.bm25,
        channels.graph,
        channels.keyword,
    ]
    .into_iter()
    .flatten()
    {
        for (id, _) in &ch.results {
            if seen.insert(id) {
                all_ids.push(id);
            }
        }
    }

    let mut fused: Vec<FusedResult<I>> = all_ids
        .iter()
        .map(|id| {
            let mut rrf_score = 0.0;

            let vector_hit = rank_and_score(&vector_ranks, id);
            if let Some((rank, _)) = vector_hit {
                rrf_score += 1.0 / (config.k + rank);
            }
            let bm25_hit = rank_and_score(&bm25_ranks, id);
            if let Some((rank, _)) = bm25_hit {
                rrf_score += config.bm25_weight / (config.k + rank);
            }
            let graph_hit = rank_and_score(&graph_ranks, id);
            if let Some((rank, _)) = graph_hit {
                rrf_score += config.graph_weight / (config.k + rank);
            }
            if let Some((rank, _)) = rank_and_score(&keyword_ranks, id) {
                rrf_score += config.keyword_weight / (config.k + rank);
            }

            FusedResult {
                doc_id: (*id).clone(),
                rrf_score,
                vector_raw_score: vector_hit.map(|(_, score)| score),
                bm25_raw_score: bm25_hit.map(|(_, score)| score),
                graph_raw_score: graph_hit.map(|(_, score)| score),
            }
        })
        .collect();

    fused.sort_by(|a, b| {
        b.rrf_score
            .partial_cmp(&a.rrf_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    fused.truncate(config.top_k);
    fused
}

/// 对向量检索通道执行 RRF 融合。
///
/// 用法:
/// - 当只有向量通道 (无 BM25、无图谱、无关键词镜像) 时使用。
/// - 内部委托 `rrf_fuse_optional`，向量权重恒为 1.0。
///
/// 参数:
/// - `vector_results`: 向量通道的排序结果。
/// - `config`: RRF 融合配置。
///
/// 返回:
/// - 按 RRF 分数降序排列的融合结果，最多 `config.top_k` 条。
pub fn rrf_single_channel<I: Clone + std::hash::Hash + Eq + std::fmt::Debug>(
    vector_results: &ChannelResult<I>,
    config: &RrfConfig,
) -> Vec<FusedResult<I>> {
    rrf_fuse_optional(
        &OptionalChannels {
            vector: Some(vector_results),
            bm25: None,
            graph: None,
            keyword: None,
        },
        config,
    )
}

/// 向量 + BM25 专用入口。
///
/// 用法:
/// - 仅当检索结果确由"向量 + BM25"两通道构成时使用。
/// - 两项权重按通道身份取值（向量恒 1.0、BM25 取 `config.bm25_weight`），
///   与入参位置无关。
/// - 其他通道组合请用 `rrf_fuse_optional`（避免用入参位置表达通道身份导致权重串用）。
///
/// 公式:
/// - RRF_score = 1.0 / (k + v_rank) + bm25_weight / (k + b_rank)
///
/// 参数:
/// - `vector_results`: 向量通道的排序结果。
/// - `bm25_results`: BM25 通道的排序结果。
/// - `config`: RRF 融合配置。
///
/// 返回:
/// - 按 RRF 分数降序排列的融合结果，最多 `config.top_k` 条。
pub fn rrf_two_channels<I: Clone + std::hash::Hash + Eq + std::fmt::Debug>(
    vector_results: &ChannelResult<I>,
    bm25_results: &ChannelResult<I>,
    config: &RrfConfig,
) -> Vec<FusedResult<I>> {
    rrf_fuse_optional(
        &OptionalChannels {
            vector: Some(vector_results),
            bm25: Some(bm25_results),
            graph: None,
            keyword: None,
        },
        config,
    )
}

/// 对向量 + BM25 + 图谱三通道执行 RRF 融合。
///
/// 用法:
/// - 当检索结果为完整的向量 + BM25 + 图谱三通道时使用。
/// - 三通道权重按通道身份取值（向量恒 1.0、BM25 取 `config.bm25_weight`、
///   图谱取 `config.graph_weight`）；其他通道组合请用 `rrf_fuse_optional`。
///
/// 公式:
/// - RRF_score = 1.0/(k+v_rank) + bm25_weight/(k+b_rank) + graph_weight/(k+g_rank)
///
/// 参数:
/// - `vector_results`: 向量通道结果。
/// - `bm25_results`: BM25 通道结果。
/// - `graph_results`: 图谱通道结果。
/// - `config`: RRF 融合配置。
///
/// 返回:
/// - 按 RRF 分数降序排列的融合结果，最多 `config.top_k` 条。
pub fn rrf_fuse<I: Clone + std::hash::Hash + Eq + std::fmt::Debug>(
    vector_results: &ChannelResult<I>,
    bm25_results: &ChannelResult<I>,
    graph_results: &ChannelResult<I>,
    config: &RrfConfig,
) -> Vec<FusedResult<I>> {
    rrf_fuse_optional(
        &OptionalChannels {
            vector: Some(vector_results),
            bm25: Some(bm25_results),
            graph: Some(graph_results),
            keyword: None,
        },
        config,
    )
}

// =========================================================
// 含关键词镜像通道的融合
// =========================================================

/// 向量 + BM25 + 图谱 + 关键词镜像四通道 RRF 融合。
///
/// 用法:
/// - 当关键词镜像（KeywordService CompositeIndex）作为第四检索通道产生结果时使用；
///   关键词通道缺席时改用 `rrf_fuse_optional` 或其他固定组合包装函数。
/// - 前三通道可缺席（传 None），缺席通道不产生贡献项；关键词通道视为存在。
///
/// 公式:
/// - `RRF_score = [向量项] + bm25_weight·[BM25项] + graph_weight·[图谱项]
///                + keyword_weight·[关键词项]`
/// - 仅对文档实际命中的通道求和；通道整体缺席或文档未命中该通道记 0 贡献。
/// - 向量通道权重恒为 1（与既有融合公式一致，保证三通道既有贡献延续）。
///
/// 参数:
/// - `vector_results`: 向量通道结果（缺席传 None）。
/// - `bm25_results`: BM25 通道结果（缺席传 None）。
/// - `graph_results`: 图谱通道结果（缺席传 None）。
/// - `keyword_results`: 关键词镜像通道结果（调用方保证有数据）。
/// - `config`: RRF 融合配置（含 `keyword_weight`）。
///
/// 返回:
/// - 按 RRF 分数降序排列的融合结果，最多 `config.top_k` 条。
pub fn rrf_fuse_with_keyword<I: Clone + std::hash::Hash + Eq + std::fmt::Debug>(
    vector_results: Option<&ChannelResult<I>>,
    bm25_results: Option<&ChannelResult<I>>,
    graph_results: Option<&ChannelResult<I>>,
    keyword_results: &ChannelResult<I>,
    config: &RrfConfig,
) -> Vec<FusedResult<I>> {
    rrf_fuse_optional(
        &OptionalChannels {
            vector: vector_results,
            bm25: bm25_results,
            graph: graph_results,
            keyword: Some(keyword_results),
        },
        config,
    )
}

/// 构建通道排名映射：doc_id → (rank, raw_score)（索引 0 对应 rank=1）。
fn channel_rank_map<I: Clone + std::hash::Hash + Eq>(
    ch: &ChannelResult<I>,
) -> std::collections::HashMap<&I, (f64, f64)> {
    ch.results
        .iter()
        .enumerate()
        .map(|(idx, (id, score))| (id, ((idx + 1) as f64, *score)))
        .collect()
}

/// 查询文档在某通道的 (rank, raw_score)；通道缺席或文档未命中返回 `None`。
fn rank_and_score<I: Clone + std::hash::Hash + Eq>(
    ranks: &Option<std::collections::HashMap<&I, (f64, f64)>>,
    id: &I,
) -> Option<(f64, f64)> {
    ranks.as_ref()?.get(id).copied()
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
