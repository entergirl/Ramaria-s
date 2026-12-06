//! crates/ramaria-eval/src/command.rs - 评测命令与执行分发
//!
//! 设计特点:
//! - 命令枚举只承载参数，不持有引擎与宿主句柄
//! - 无参进入评测台（TTY 为 TUI，非 TTY 回退沙盒行模式）
//! - 语料校验、基线建库与批量运行已落地，报告与产物摘要直出标准输出
//! - 未实现子命令统一返回 unsupported，文案带子命令名
//! - 错误走 core 结构化错误，由入口层统一映射 exit code

use std::path::PathBuf;

use ramaria_core::error::{RamariaError, RamariaResult};

use crate::EvalContext;
use crate::l2_rerun::BatchBy;
use crate::run::Pipeline;

/// 评测子命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalCommand {
    /// 按语料与矩阵批量运行
    Run {
        /// 语料名（缺省用基线登记的主语料）
        corpus: Option<String>,
        /// 矩阵定义文件
        matrix: Option<PathBuf>,
        /// 产物输出路径
        output: Option<PathBuf>,
    },
    /// 校验本地语料完整性
    CorpusVerify {
        /// 语料名
        name: String,
        /// 语言标签（zh / en；缺省校验注册表内全部文件）
        language: Option<String>,
    },
    /// 生成基线库与指纹
    Baseline {
        /// 语料名
        corpus: Option<String>,
        /// 规模与跨度档位
        tier: Option<String>,
        /// 语言标签（zh / en）
        language: Option<String>,
        /// 产物输出路径
        output: Option<PathBuf>,
        /// 只回填 artifact 映射（必须显式给档位）
        artifacts: bool,
    },
    /// 对已有运行结果判分
    Score {
        /// 运行 id（也可以是运行根目录路径）
        run_id: String,
        /// 跳过 judge 判分，只产出确定性指标
        no_judge: bool,
    },
    /// 生成运行报告
    Report {
        /// 运行 id（也可以是运行根目录路径）
        run_id: String,
        /// 压缩层 oracle 的运行 id（缺省尝试运行根下的 oracle）
        oracle: Option<String>,
        /// 额外对照运行（可重复）
        compare: Vec<String>,
        /// 报告输出目录（缺省为运行根下 report）
        output: Option<PathBuf>,
    },
    /// 以预置上下文跑压缩层 oracle
    Oracle {
        /// 被引用的运行 id（也可以是运行根目录路径）
        run_id: String,
        /// oracle 管线名（四档之一，由评测层解析）
        pipeline: String,
        /// 产物输出路径（缺省为被引用运行根下对应子目录）
        output: Option<PathBuf>,
    },
    /// 重算并冻结可答题集
    Freeze {
        /// 被引用的运行 id（可重复）
        runs: Vec<String>,
        /// 输出目录（缺省 `.eval/frozen`）
        output: Option<PathBuf>,
        /// 只核对既有冻结文件，不写盘
        check: bool,
    },
    /// 对两次已判分运行做逐题配对比较
    Compare {
        /// 左侧运行 id（也可以是运行根目录路径）
        left: String,
        /// 右侧运行 id
        right: String,
        /// 报告输出目录（缺省为左侧运行根下 compare）
        output: Option<PathBuf>,
        /// 忽略预算差异，按档位与管线配对（调参预算轴用）
        ignore_budget: bool,
    },
    /// 对单个基线库做规模测量
    Scale {
        /// 基线目录或库文件
        target: PathBuf,
        /// 档位名（缺省取目录名 / 文件名去扩展名）
        label: Option<String>,
        /// 冷跑次数
        cold_runs: u32,
        /// 热跑与语料戳计时次数
        warm_runs: u32,
        /// 召回查询（可重复）
        queries: Vec<String>,
        /// 配置覆盖文件（替换目标目录配置）
        config: Option<PathBuf>,
        /// 产物目录（缺省 `.eval/scale/<label>`）
        output: Option<PathBuf>,
    },
    /// 在基线副本上重置 L2 状态并重跑事件提取（取证）
    L2Rerun {
        /// 基线目录或库文件
        target: PathBuf,
        /// 配置覆盖文件（替换目标目录配置）
        config: Option<PathBuf>,
        /// 目标人格 uid（缺省取库内第一个 persona）
        persona: Option<String>,
        /// 分批口径（固定条数或按会话）
        batch_by: BatchBy,
        /// 每批 L1 条数（0 表示一次全量重跑）
        batch_size: u32,
        /// 产物目录（缺省 `.eval/runs/l2-rerun`）
        output: Option<PathBuf>,
    },
}

impl EvalCommand {
    /// 子命令名（用于错误文案）。
    pub fn name(&self) -> &'static str {
        match self {
            Self::Run { .. } => "run",
            Self::CorpusVerify { .. } => "corpus verify",
            Self::Baseline { .. } => "baseline",
            Self::Score { .. } => "score",
            Self::Report { .. } => "report",
            Self::Oracle { .. } => "oracle",
            Self::Freeze { .. } => "freeze",
            Self::Compare { .. } => "compare",
            Self::Scale { .. } => "scale",
            Self::L2Rerun { .. } => "l2-rerun",
        }
    }
}

/// 执行评测命令。
///
/// 参数:
/// - `command`: `None` 表示未给子命令（进入评测台，默认沙盒）；
/// - `context`: 宿主上下文（用户库路径等），透传给评测台。
///
/// 返回:
/// - 无参：TTY 下进入评测台，非 TTY 读取标准输入并运行沙盒（报告写标准输出）；
/// - `corpus verify`：校验通过时报告写标准输出，失败返回结构化错误；
/// - `baseline`：逐档建库并导出产物，摘要写标准输出；带 `artifacts` 时只回填 artifact 映射；
/// - `run`：按矩阵批量运行，摘要写标准输出（已存在运行根则续跑）；
/// - `score`：对已有运行结果判分，产物写运行根下 `score/`，摘要写标准输出；
/// - `oracle`：以预置上下文复用被引用运行的矩阵跑一遍，摘要写标准输出；
/// - `freeze`：从运行产物重算可答题集并落盘（或只核对既有文件），摘要写标准输出；
/// - `compare`：对两次已判分运行做逐题配对比较，产物写输出目录（缺省左侧运行根下 `compare/`）；
/// - `scale`：对单个基线库做规模测量，产物写输出目录（缺省 `.eval/scale/<label>`），摘要写标准输出；
/// - `l2-rerun`：在基线副本上重置 L2 状态后重跑事件提取，产物写输出目录，摘要写标准输出；
/// - 其余子命令：`Unsupported`（尚未实现）。
pub async fn run(command: Option<EvalCommand>, context: EvalContext) -> RamariaResult<()> {
    match command {
        None => crate::tui::run(context.user_db, context.backend).await,
        Some(EvalCommand::CorpusVerify { name, language }) => {
            crate::corpus::verify_command(&name, language.as_deref())
        }
        Some(EvalCommand::Baseline {
            corpus,
            tier,
            language,
            output,
            artifacts: true,
        }) => {
            let report = crate::baseline::backfill(corpus, tier, language, output).await?;
            println!("{}", report.render());
            Ok(())
        }
        Some(EvalCommand::Baseline {
            corpus,
            tier,
            language,
            output,
            artifacts: false,
        }) => {
            let report = crate::baseline::run(corpus, tier, language, output).await?;
            println!("{}", report.render());
            Ok(())
        }
        Some(EvalCommand::Run {
            corpus,
            matrix,
            output,
        }) => {
            let report = crate::run::run(corpus, matrix, output).await?;
            println!("{}", report.render());
            Ok(())
        }
        Some(EvalCommand::Score { run_id, no_judge }) => {
            let cwd = std::env::current_dir()
                .map_err(|error| RamariaError::io("读取当前工作目录失败", Some(error)))?;
            let root = crate::score::resolve_run_root(&cwd, &run_id);
            let (report, usage) =
                crate::score::run(&root, crate::score::ScoreOptions { no_judge }).await?;
            println!(
                "{}",
                report.render(&crate::score::ScoreReport::dir_of(&root), &usage.total)
            );
            Ok(())
        }
        Some(EvalCommand::Report {
            run_id,
            oracle,
            compare,
            output,
        }) => {
            let cwd = std::env::current_dir()
                .map_err(|error| RamariaError::io("读取当前工作目录失败", Some(error)))?;
            let outcome = crate::report::run(
                &cwd,
                &crate::report::ReportOptions {
                    run_id,
                    oracle,
                    compare,
                    output,
                },
            )?;
            print!("{}", outcome.render());
            Ok(())
        }
        Some(EvalCommand::Oracle {
            run_id,
            pipeline,
            output,
        }) => {
            let pipeline = Pipeline::parse_oracle(&pipeline)?;
            let report = crate::oracle::run(&run_id, pipeline, output).await?;
            println!("{}", report.render());
            Ok(())
        }
        Some(EvalCommand::Freeze {
            runs,
            output,
            check,
        }) => {
            let cwd = std::env::current_dir()
                .map_err(|error| RamariaError::io("读取当前工作目录失败", Some(error)))?;
            let report = crate::run::freeze(
                &cwd,
                &crate::run::FreezeOptions {
                    runs,
                    output,
                    check,
                },
            )?;
            print!("{}", report.render());
            Ok(())
        }
        Some(EvalCommand::Compare {
            left,
            right,
            output,
            ignore_budget,
        }) => {
            let cwd = std::env::current_dir()
                .map_err(|error| RamariaError::io("读取当前工作目录失败", Some(error)))?;
            let outcome = crate::compare::run(
                &cwd,
                crate::compare::CompareOptions {
                    left,
                    right,
                    output,
                    ignore_budget,
                },
            )?;
            print!("{}", outcome.render());
            Ok(())
        }
        Some(EvalCommand::Scale {
            target,
            label,
            cold_runs,
            warm_runs,
            queries,
            config,
            output,
        }) => {
            let report = crate::scale::run(crate::scale::ScaleOptions {
                target,
                label,
                cold_runs,
                warm_runs,
                queries,
                config,
                output,
            })
            .await?;
            println!("{}", report.summary());
            Ok(())
        }
        Some(EvalCommand::L2Rerun {
            target,
            config,
            persona,
            batch_by,
            batch_size,
            output,
        }) => {
            let report = crate::l2_rerun::run(crate::l2_rerun::L2RerunOptions {
                target,
                config,
                persona,
                batch_by,
                batch_size,
                output,
            })
            .await?;
            println!("{}", report.summary());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 报告子命令对不存在的运行在读取产物前失败。
    #[tokio::test]
    async fn report_rejects_unknown_run() {
        let missing = std::env::temp_dir().join("ramaria-eval-report-missing-run");
        let err = run(
            Some(EvalCommand::Report {
                run_id: missing.to_string_lossy().to_string(),
                oracle: None,
                compare: Vec::new(),
                output: None,
            }),
            EvalContext::default(),
        )
        .await
        .expect_err("未知运行应报错");
        assert!(
            matches!(&err, RamariaError::Validation { .. }),
            "应为 Validation，实际 {err:?}"
        );
        assert!(
            err.to_string().contains("运行目录不存在"),
            "文案应提示运行目录不存在，实际 {err}"
        );
    }

    /// 未知语料在校验前即报错，不触碰文件系统。
    #[tokio::test]
    async fn corpus_verify_rejects_unknown_corpus() {
        let err = run(
            Some(EvalCommand::CorpusVerify {
                name: "nope".into(),
                language: None,
            }),
            EvalContext::default(),
        )
        .await
        .expect_err("未知语料应报错");
        assert!(
            matches!(&err, RamariaError::Validation { .. }),
            "应为 Validation，实际 {err:?}"
        );
        assert!(
            err.to_string().contains("未知语料"),
            "文案应含未知语料，实际 {err}"
        );
    }

    /// 语言标签非法时在读取文件前失败。
    #[tokio::test]
    async fn corpus_verify_rejects_unknown_language() {
        let err = run(
            Some(EvalCommand::CorpusVerify {
                name: "lifebench".into(),
                language: Some("fr".into()),
            }),
            EvalContext::default(),
        )
        .await
        .expect_err("非法语言应报错");
        assert!(
            matches!(&err, RamariaError::Validation { .. }),
            "应为 Validation，实际 {err:?}"
        );
        assert!(
            err.to_string().contains("未知语料语言"),
            "文案应含语言取值，实际 {err}"
        );
    }

    /// 每个子命令都有稳定名称（提示与错误文案共用）。
    #[test]
    fn name_covers_all_subcommands() {
        let cases = [
            (
                EvalCommand::Run {
                    corpus: None,
                    matrix: None,
                    output: None,
                },
                "run",
            ),
            (
                EvalCommand::CorpusVerify {
                    name: "x".into(),
                    language: None,
                },
                "corpus verify",
            ),
            (
                EvalCommand::Baseline {
                    corpus: None,
                    tier: None,
                    language: None,
                    output: None,
                    artifacts: false,
                },
                "baseline",
            ),
            (
                EvalCommand::Score {
                    run_id: "r".into(),
                    no_judge: false,
                },
                "score",
            ),
            (
                EvalCommand::Report {
                    run_id: "r".into(),
                    oracle: None,
                    compare: Vec::new(),
                    output: None,
                },
                "report",
            ),
            (
                EvalCommand::Oracle {
                    run_id: "r".into(),
                    pipeline: "oracle-l1".into(),
                    output: None,
                },
                "oracle",
            ),
            (
                EvalCommand::Freeze {
                    runs: vec!["r".into()],
                    output: None,
                    check: false,
                },
                "freeze",
            ),
            (
                EvalCommand::Compare {
                    left: "a".into(),
                    right: "b".into(),
                    output: None,
                    ignore_budget: false,
                },
                "compare",
            ),
            (
                EvalCommand::Scale {
                    target: PathBuf::from("baseline"),
                    label: None,
                    cold_runs: 3,
                    warm_runs: 20,
                    queries: Vec::new(),
                    config: None,
                    output: None,
                },
                "scale",
            ),
            (
                EvalCommand::L2Rerun {
                    target: PathBuf::from("baseline"),
                    config: None,
                    persona: None,
                    batch_by: BatchBy::L1Count,
                    batch_size: 20,
                    output: None,
                },
                "l2-rerun",
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(command.name(), expected);
        }
    }
}
