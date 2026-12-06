//! crates/ramaria-cli/src/cli/eval.rs - 评测子命令参数定义
//!
//! 设计特点:
//! - 评测命令族的 clap 参数定义单独成文件，控制顶层定义文件规模
//! - `corpus` 的二级动词（verify）在此展开，参数只表达类型与缺省
//! - 沙盒后端来源与独立配置参数只对无子命令调用生效，取值域由 clap 收敛
//! - 语义校验（语言标签、语料名、文件存在性）留给评测层

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};

/// 沙盒后端来源参数。
///
/// 字段约定:
/// - `Inherit`: 继承当前用户配置（缺省）；
/// - `Local` / `Cloud`: 本次运行使用独立配置，配套 `--base-url` / `--model` / `--embedding-path`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum BackendModeArg {
    /// 继承当前用户配置
    Inherit,
    /// 本地模型
    Local,
    /// 云端模型
    Cloud,
}

impl std::fmt::Display for BackendModeArg {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            Self::Inherit => "inherit",
            Self::Local => "local",
            Self::Cloud => "cloud",
        };
        formatter.write_str(value)
    }
}

/// 重跑分批口径。
///
/// 字段约定:
/// - `L1Count`: 按固定 L1 条数分批；
/// - `Session`: 按会话分组逐组重放。
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum BatchByArg {
    /// 按固定 L1 条数分批
    #[value(name = "l1-count")]
    L1Count,
    /// 按会话分组逐组重放
    Session,
}

/// 评测子命令组（无子命令时进入评测台，默认沙盒）。
#[derive(Args)]
pub(crate) struct EvalArgs {
    /// 评测台沙盒的后端来源（只对无子命令调用生效）
    #[arg(long, value_enum, default_value_t = BackendModeArg::Inherit)]
    pub(crate) backend: BackendModeArg,

    /// 独立后端的模型服务地址（本地留空用默认地址）
    #[arg(long)]
    pub(crate) base_url: Option<String>,

    /// 独立后端的模型标识（本地留空由服务端选择）
    #[arg(long)]
    pub(crate) model: Option<String>,

    /// 独立后端的向量模型目录（留空则向量通道降级）
    #[arg(long)]
    pub(crate) embedding_path: Option<PathBuf>,

    /// 评测子命令（缺省进入评测台，默认沙盒）
    #[command(subcommand)]
    pub(crate) command: Option<EvalCmd>,
}

/// 评测子命令。
#[derive(Subcommand)]
pub(crate) enum EvalCmd {
    /// 按语料与矩阵批量运行
    Run {
        /// 语料名（缺省用基线登记的主语料）
        #[arg(long)]
        corpus: Option<String>,

        /// 矩阵定义文件
        #[arg(long)]
        matrix: Option<PathBuf>,

        /// 产物输出路径
        #[arg(long)]
        output: Option<PathBuf>,
    },

    /// 语料管理（verify: 校验本地副本）
    #[command(subcommand)]
    Corpus(CorpusCmd),

    /// 生成基线库与指纹
    Baseline {
        /// 语料名（缺省用基线登记的主语料）
        #[arg(long)]
        corpus: Option<String>,

        /// 规模与跨度档位
        #[arg(long)]
        tier: Option<String>,

        /// 语料语言（zh / en）
        #[arg(long)]
        language: Option<String>,

        /// 产物输出路径
        #[arg(long)]
        output: Option<PathBuf>,

        /// 只回填 artifact 映射（需同时给 --tier）
        #[arg(long)]
        artifacts: bool,
    },

    /// 对已有运行结果判分
    Score {
        /// 运行 id（也可以是运行根目录路径）
        run_id: String,

        /// 跳过 judge 判分，只产出确定性指标
        #[arg(long)]
        no_judge: bool,
    },

    /// 生成运行报告
    Report {
        /// 运行 id（也可以是运行根目录路径）
        run_id: String,

        /// 压缩层 oracle 的运行 id（缺省尝试运行根下的 oracle）
        #[arg(long)]
        oracle: Option<String>,

        /// 额外对照运行（可重复），用于预算轴或其它对照
        #[arg(long = "compare")]
        compare: Vec<String>,

        /// 报告输出目录（缺省为运行根下 report）
        #[arg(long)]
        output: Option<PathBuf>,
    },

    /// 以预置上下文跑压缩层 oracle
    Oracle {
        /// 被引用的运行 id（也可以是运行根目录路径）
        run_id: String,

        /// oracle 管线（oracle-l1 / oracle-l1+evidence / oracle-raw-1600 / oracle-raw-full）
        #[arg(long, default_value = "oracle-l1")]
        pipeline: String,

        /// 产物输出路径（缺省为被引用运行根下对应子目录）
        #[arg(long)]
        output: Option<PathBuf>,
    },

    /// 重算并冻结可答题集
    Freeze {
        /// 被引用的运行 id（可重复）
        #[arg(long = "run", required = true)]
        runs: Vec<String>,

        /// 输出目录（缺省 .eval/frozen）
        #[arg(long)]
        output: Option<PathBuf>,

        /// 只核对既有冻结文件，不写盘
        #[arg(long)]
        check: bool,
    },

    /// 对两次已判分运行做逐题配对比较
    Compare {
        /// 左侧运行 id（也可以是运行根目录路径）
        left: String,

        /// 右侧运行 id
        right: String,

        /// 报告输出目录（缺省为左侧运行根下 compare）
        #[arg(long)]
        output: Option<PathBuf>,

        /// 忽略预算差异，按档位与管线配对（调参预算轴用）
        #[arg(long)]
        ignore_budget: bool,
    },

    /// 对单个基线库做规模测量（输出 JSON 与 Markdown）
    Scale {
        /// 基线目录或库文件
        #[arg(long)]
        target: PathBuf,

        /// 档位名（缺省取目录名 / 文件名去扩展名）
        #[arg(long)]
        label: Option<String>,

        /// 冷跑次数（每次新建引擎后测首次召回）
        #[arg(long, default_value_t = 3)]
        cold_runs: u32,

        /// 热跑与语料戳计时次数
        #[arg(long, default_value_t = 20)]
        warm_runs: u32,

        /// 召回查询（可重复，缺省用三条通用中文查询）
        #[arg(long = "query")]
        query: Vec<String>,

        /// 配置覆盖文件（替换目标目录的 config.toml）
        #[arg(long)]
        config: Option<PathBuf>,

        /// 产物目录（缺省 .eval/scale/<label>）
        #[arg(long)]
        output: Option<PathBuf>,
    },

    /// 在基线副本上重置 L2 状态并重跑事件提取（输出 JSON 与 Markdown）
    L2Rerun {
        /// 基线目录或库文件
        #[arg(long)]
        target: PathBuf,

        /// 配置覆盖文件（替换目标目录的 config.toml）
        #[arg(long)]
        config: Option<PathBuf>,

        /// 目标人格 uid（缺省取库内第一个 persona）
        #[arg(long)]
        persona: Option<String>,

        /// 分批口径（session 时忽略 --batch-size）
        #[arg(long, value_enum, default_value_t = BatchByArg::L1Count)]
        batch_by: BatchByArg,

        /// 每批 L1 条数（0 表示一次全量重跑）
        #[arg(long, default_value_t = 20)]
        batch_size: u32,

        /// 产物目录（缺省 .eval/runs/l2-rerun）
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

/// 语料管理子命令。
#[derive(Subcommand)]
pub(crate) enum CorpusCmd {
    /// 校验本地语料的完整性
    Verify {
        /// 语料名（如 lifebench）
        name: String,

        /// 语料语言（zh / en；留空校验注册表内全部文件）
        #[arg(long)]
        language: Option<String>,
    },
}
