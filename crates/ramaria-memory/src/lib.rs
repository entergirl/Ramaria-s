//! crates/ramaria-memory/src/lib.rs - Ramaria 记忆系统核心模块
//!
//! 设计特点:
//! - 实现完整的分层记忆管线: L0→L1 摘要、L1→L2 事件提取、L2→L3 性格推断
//! - 提供通用记忆运算: Ebbinghaus 衰减、RRF 多通道融合
//! - L1 摘要: 取消息→格式化→调LLM→解析JSON→校验→存L1+写关键词
//! - 事件提取: 按触发条件取L1→调LLM→解析结构化事件→降级兜底→生成paraphrase
//! - 所有 LLM 依赖通过 `LlmProvider` trait 注入，便于 mock 测试
//! - 纯数学模块（decay/rrf）零 I/O，不依赖数据库或异步运行时

pub mod behavior;
pub mod bm25;
pub mod chat;
pub mod decay;
pub mod event;
pub mod example;
pub mod fact;
pub mod graph_retriever;
pub mod inference;
pub mod init;
pub mod job;
pub mod keyword;
pub mod l1;
pub mod llm_gate;
pub mod preset;
pub mod prompt;
pub mod rag;
pub mod rebuild;
pub mod recall;
pub mod retriever;
pub mod rrf;
mod similarity; // 内部共享工具（相似度统一实现，不暴露到公共 API）
pub mod style;
pub mod token_budget;
pub mod trace;
mod utils;
pub mod utt;
pub mod vector; // 内部共享工具（不暴露到公共 API）

// =========================================================
// 公共 re-export
// =========================================================

// Decay
pub use decay::{
    DecayConfig, adjust_distance, apply_access_boost, calc_decay_r, calc_decay_weight,
    calc_retention,
};

// RRF
pub use rrf::{
    ChannelResult, FusedResult, OptionalChannels, RrfConfig, rrf_fuse, rrf_fuse_optional,
    rrf_fuse_with_keyword, rrf_single_channel, rrf_two_channels,
};

// BM25 全文检索
pub use bm25::{Bm25Config, Bm25Index, DocId, tokenize, tokenize_fields};

// Vector 向量检索
pub use vector::{
    BruteForceIndex, VectorEntry, VectorHit, VectorIndex, VectorIndexConfig, VectorIndexError,
    make_vector_label, parse_vector_label,
};

// Graph 图谱检索
pub use graph_retriever::{
    GraphEdge, GraphHit, GraphNode, GraphRetriever, GraphRetrieverConfig, graph_hits_to_rrf_pairs,
};

// Retriever 三通道组合检索
pub use retriever::{
    CandidateStats, L1DocView, L2DocView, Retriever, RetrieverConfig, SearchRequest, SearchResult,
    resolve_recall_quotas,
};

// RAG Persona-Aware 检索增强生成
// 注：PersonaKind 已统一到 ramaria_core::types，不再从此模块 re-export
pub use rag::{RagConfig, filter_by_persona, format_context_text};

// 召回装配共用实现（在线管线与服务层同源）
pub use recall::{
    KeywordMirrorSource, RecallChannels, RecallGates, RecallHit, RecallInput, RecallMemoryLayers,
    RecallOptions, RecallOutput, RetrieverSource, assemble_recall, assemble_recall_with,
};

// L1 Summarizer
pub use l1::{L1Summarizer, L1SummarizerConfig};

// Examples 回复对抽取（examples 写侧）
pub use example::{ExampleSaveStats, ExtractedPair, extract_and_save_for_session, extract_pairs};

// Event Extractor & TopicBatcher
pub use event::{
    DegradeConfig, EventExtractor, EventExtractorConfig, L1Item, ParaphraseConfig,
    TopicBatcherConfig, TopicCluster, build_degraded_event, compute_information_retention,
    degraded_confidence, generate_paraphrase,
};

// Inference ( + + — 性格推断全管线)
pub use inference::{
    AdmissionTrack,
    // 统计 + 聚类 + 收缩
    AttitudeSample,
    CROSS_VERSION_MATCH_THRESHOLD,
    CalibratedWeightConfig,
    // 漂移检测 + 置信度更新
    CalibrationConfig,
    CalibrationDiff,
    CalibrationTracker,
    CategoryDriftResult,
    CategoryEventData,
    // LLM 推断 + 后处理
    CategorySignal,
    CategoryStats,
    // 因果链特征（A8）
    CausalChainFeatures,
    CausalEmotionTrend,
    CausalLatencyStats,
    ClassifiedEvents,
    ClusterAssignment,
    ClusterDescription,
    ClusteringConfig,
    ClusteringResult,
    ConfidenceConfig,
    ConfidenceSummary,
    ConsistencyAnalysis,
    CrossCategoryMetrics,
    // 跨版本簇匹配
    CrossVersionMatch,
    CrossVersionMatchResult,
    CyclePattern,
    DiffAction,
    DimensionDriftResult,
    DriftConfig,
    DriftSummary,
    EventEnrichment,
    HistoricalSnapshot,
    InferenceResult,
    InferredTrait,
    InferrerConfig,
    LayerAdmission,
    LayerAdmissionDiagnostics,
    LayerCandidate,
    LayerStat,
    // 置信度下限（active / candidate 收敛）
    MIN_TRAIT_CONFIDENCE,
    PerLayerStats,
    PhaseBResult,
    PhaseBSource,
    PhaseCResult,
    PostProcessResult,
    RejectedCategory,
    RepresentativeEvent,
    ShrinkConfig,
    ShrinkPrior,
    StatsConfig,
    StatsSummary,
    TentativePromotionConfig,
    TentativePromotionResult,
    TraitConfidenceUpdate,
    TraitDiff,
    apply_confidence_floor,
    apply_layered_shrinkage,
    build_layer_hints_from_traits,
    build_step1_prompt,
    build_step2_prompt,
    build_step3_prompt,
    calibrate_salience,
    classify_event,
    classify_events,
    compute_calibrated_weight,
    compute_calibrated_weights_batch,
    compute_calibration_diff,
    compute_category_stats,
    compute_confidence,
    compute_consistency,
    compute_cross_category_metrics,
    compute_domain_prior,
    compute_dynamic_gamma,
    compute_e_delta,
    compute_e_total,
    compute_emotional_stability,
    compute_global_stats,
    compute_layer_admission,
    compute_narrative_consistency,
    compute_share_kurtosis,
    compute_share_skewness,
    compute_simple_weight,
    compute_simple_weights_batch,
    compute_trait_diff,
    cosine_similarity,
    detect_category_drift,
    detect_dimension_drift,
    extract_causal_features,
    extract_causal_features_extended,
    extract_primary_category,
    format_causal_features_text,
    generate_semantic_label,
    generate_semantic_labels_for_clusters,
    group_by_category,
    logit,
    match_category,
    match_clusters_cross_version,
    merge_consistency,
    merge_cross_user_prior,
    mock_infer,
    permutation_test,
    post_process_inference,
    prefilter_events,
    promote_tentative_events,
    query_cross_version_matches,
    run_clustering,
    run_confidence_update,
    run_drift_detection,
    run_phase_a_stats,
    run_phase_b_inference,
    run_phase_c_update,
    run_shrinkage_layered,
    select_representative_events,
    shrink_category,
    shrink_presentation,
    shrink_share,
    shrink_valence,
    sigmoid,
    simple_density_cluster,
    situation_multiplier,
    time_decay_weight,
    unified_default_prior,
    update_trait_confidence,
    wasserstein_1d,
    weighted_mean,
    weighted_ratio,
    weighted_variance,
};

// Keyword 关键词处理
pub use keyword::{
    AliasConflict, AliasManager, BigramNormalizer, BigramWithDictionaryNormalizer,
    CommaSeparatedNormalizer, CompositeIndex, CompositeIndexConfig, DefaultScoringStrategy,
    FuzzyKeywordIndex, KeywordIndex, KeywordNormalizer, KeywordPool, PoolEntry, ScoringStrategy,
};

// Style 表达层风格统计（A3）
pub use style::{
    BaselinePool, MetricKey, PersonaFreq, StyleSignificant, StyleStats, analyze_significance,
    generate_style_rule, is_significant, render_template_rule, z_test,
};

// Init 冷启动
pub use init::{
    ColdStartConfig, ColdStartResult, DecomposedProfile, PersonaToml, SHARED_CHAT_STYLE_RULES,
    decompose_profile_text, initialize_rama_persona, parse_persona_toml, resolve_chat_style_rules,
};

// Preset 预设格式解析（persona.toml 超集 / ST 角色卡 / PNG 角色卡提取 / 序列化与预览）
pub use preset::{
    BlocksPreview, CountPreview, DecomposePreview, DecomposedEntries, EntryDecision, ExampleEntry,
    ExistingProfile, FactEntry, HintLevel, IdentityPreview, IdentitySection, ImportPlan,
    KindSource, ParsedPreset, PersonaSection, PlanOptions, Planned, PresetFormat, PresetHint,
    PresetParseContext, PresetPreview, PreviewMode, PreviewOptions, PromptPatch, PromptPlan,
    PromptPreview, RegistrationPlan, RegistrationPreview, ResolvedRegistration, RuleEntry,
    SkipCategory, SkipItem, SkipReason, SkippedEntry, TraitEntry, TraitsPreview, TraitsSection,
    WillWritePreview, build_preview, build_preview_from_plan, extract_chara_text, parse_preset,
    parse_st_json, parse_st_png, parse_toml, plan_import, resolve_registration, to_superset_toml,
};

// Job 后台任务管理
pub use job::{JobManager, JobManagerConfig, JobResult, JobType, status as job_status};

// Rebuild 索引重建
pub use rebuild::{IndexRebuilder, RebuildConfig, RebuildStats, events_to_views, l1_list_to_views};

// Prompt System Prompt 构建
pub use prompt::{
    builder::{
        BuiltPrompt, CoordinatedPrompt, PromptConfig, PromptContext, PromptPart, PromptPartKind,
        assemble_prompt, assemble_prompt_coordinated, assemble_prompt_with_memory,
        build_cross_session_narrative, join_prompt_parts, render_prompt_parts,
    },
    example_selector::{ExampleSelector, ExampleSelectorConfig, extract_keywords},
    memory_select::{MemorySelection, MemoryUnit, MemoryUnitKind, select_memory_units},
};

// Token Budget 管理
pub use token_budget::{
    BudgetDrop, BudgetDropKind, BudgetedContext, CoordinatedInjection, TokenBudgetConfig,
    allocate_injection_budget, apply_token_budget, estimate_tokens, truncate_at_boundary,
};

// 通用解析辅助（主动对话判据复用：think 剥离与 JSON 对象提取）
pub use utils::{extract_first_json_object, strip_thinking};
