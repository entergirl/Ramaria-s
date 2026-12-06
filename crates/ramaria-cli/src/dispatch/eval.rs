//! crates/ramaria-cli/src/dispatch/eval.rs - 评测参数映射
//!
//! 设计特点:
//! - 评测参数到评测层命令的纯映射，不触碰引擎与文件系统
//! - 语义校验（语言标签、语料名、文件存在性）留给评测层
//! - 沙盒后端来源只对无子命令调用生效，与独立配置参数互斥
//! - 映射与参数校验各自集中，便于逐子命令对照

use std::path::PathBuf;

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_eval::{BatchBy, EvalCommand, EvalContext, SandboxBackendChoice, SandboxModelKind};

use crate::cli::{BackendModeArg, BatchByArg, CorpusCmd, EvalArgs, EvalCmd};

/// 评测参数 → 评测层命令（纯映射，不触碰引擎与文件系统）。
///
/// 参数:
/// - `args`: clap 解析出的评测参数组。
///
/// 返回:
/// - `None`: 未给子命令（进入沙盒界面）；
/// - `Some`: 对应评测命令，语义校验留给评测层。
pub(crate) fn eval_command(args: &EvalArgs) -> Option<EvalCommand> {
    let command = args.command.as_ref()?;
    let mapped = match command {
        EvalCmd::Run {
            corpus,
            matrix,
            output,
        } => EvalCommand::Run {
            corpus: corpus.clone(),
            matrix: matrix.clone(),
            output: output.clone(),
        },
        EvalCmd::Corpus(CorpusCmd::Verify { name, language }) => EvalCommand::CorpusVerify {
            name: name.clone(),
            language: language.clone(),
        },
        EvalCmd::Baseline {
            corpus,
            tier,
            language,
            output,
            artifacts,
        } => EvalCommand::Baseline {
            corpus: corpus.clone(),
            tier: tier.clone(),
            language: language.clone(),
            output: output.clone(),
            artifacts: *artifacts,
        },
        EvalCmd::Score { run_id, no_judge } => EvalCommand::Score {
            run_id: run_id.clone(),
            no_judge: *no_judge,
        },
        EvalCmd::Report {
            run_id,
            oracle,
            compare,
            output,
        } => EvalCommand::Report {
            run_id: run_id.clone(),
            oracle: oracle.clone(),
            compare: compare.clone(),
            output: output.clone(),
        },
        EvalCmd::Oracle {
            run_id,
            pipeline,
            output,
        } => EvalCommand::Oracle {
            run_id: run_id.clone(),
            pipeline: pipeline.clone(),
            output: output.clone(),
        },
        EvalCmd::Freeze {
            runs,
            output,
            check,
        } => EvalCommand::Freeze {
            runs: runs.clone(),
            output: output.clone(),
            check: *check,
        },
        EvalCmd::Compare {
            left,
            right,
            output,
            ignore_budget,
        } => EvalCommand::Compare {
            left: left.clone(),
            right: right.clone(),
            output: output.clone(),
            ignore_budget: *ignore_budget,
        },
        EvalCmd::Scale {
            target,
            label,
            cold_runs,
            warm_runs,
            query,
            config,
            output,
        } => EvalCommand::Scale {
            target: target.clone(),
            label: label.clone(),
            cold_runs: *cold_runs,
            warm_runs: *warm_runs,
            queries: query.clone(),
            config: config.clone(),
            output: output.clone(),
        },
        EvalCmd::L2Rerun {
            target,
            config,
            persona,
            batch_by,
            batch_size,
            output,
        } => EvalCommand::L2Rerun {
            target: target.clone(),
            config: config.clone(),
            persona: persona.clone(),
            batch_by: match batch_by {
                BatchByArg::L1Count => BatchBy::L1Count,
                BatchByArg::Session => BatchBy::Session,
            },
            batch_size: *batch_size,
            output: output.clone(),
        },
    };
    Some(mapped)
}

/// 评测参数 → 评测运行上下文（后端来源与用户库路径）。
///
/// 参数:
/// - `args`: clap 解析出的评测参数组；
/// - `user_db`: 用户库路径（解析链已确定，供继承来源读取后端配置）。
///
/// 返回:
/// - 无子命令时返回本次沙盒的后端来源选择；
/// - 子命令带后端参数、或继承来源带独立配置参数时返回 `Validation`。
pub(crate) fn eval_context(
    args: &EvalArgs,
    user_db: Option<PathBuf>,
) -> RamariaResult<EvalContext> {
    let has_independent =
        args.base_url.is_some() || args.model.is_some() || args.embedding_path.is_some();

    if args.command.is_some() {
        if args.backend != BackendModeArg::Inherit || has_independent {
            return Err(RamariaError::validation(
                "eval 子命令不接受后端参数：后端来源只对无子命令的沙盒生效",
            ));
        }
        return Ok(EvalContext {
            user_db,
            backend: SandboxBackendChoice::Inherit,
        });
    }

    let backend = match args.backend {
        BackendModeArg::Inherit => {
            if has_independent {
                return Err(RamariaError::validation(
                    "继承模式不接受独立配置参数：先用 --backend local 或 --backend cloud",
                ));
            }
            SandboxBackendChoice::Inherit
        }
        BackendModeArg::Local | BackendModeArg::Cloud => {
            let kind = match args.backend {
                BackendModeArg::Local => SandboxModelKind::Local,
                _ => SandboxModelKind::Cloud,
            };
            SandboxBackendChoice::Independent {
                kind,
                base_url: args.base_url.clone().unwrap_or_default(),
                model_id: args.model.clone().unwrap_or_default(),
                embedding_model_path: args.embedding_path.clone(),
            }
        }
    };

    Ok(EvalContext { user_db, backend })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造只带子命令的评测参数，其余字段取缺省。
    fn args(command: Option<EvalCmd>) -> EvalArgs {
        EvalArgs {
            backend: BackendModeArg::Inherit,
            base_url: None,
            model: None,
            embedding_path: None,
            command,
        }
    }

    /// 无参数时继承当前配置，并带上用户库路径。
    #[test]
    fn eval_context_defaults_to_inherit() {
        let context = eval_context(&args(None), Some(PathBuf::from("u.db"))).expect("应构造成功");
        assert_eq!(context.user_db, Some(PathBuf::from("u.db")));
        assert_eq!(context.backend, SandboxBackendChoice::Inherit);
    }

    /// 本地来源允许空地址与空模型，交给沙盒默认地址与自动选择。
    #[test]
    fn eval_context_maps_local_without_address_or_model() {
        let mut eval = args(None);
        eval.backend = BackendModeArg::Local;
        let context = eval_context(&eval, Some(PathBuf::from("u.db"))).expect("应构造成功");
        assert_eq!(
            context.backend,
            SandboxBackendChoice::Independent {
                kind: SandboxModelKind::Local,
                base_url: String::new(),
                model_id: String::new(),
                embedding_model_path: None,
            }
        );
    }

    /// 云端来源透传地址、模型与向量目录。
    #[test]
    fn eval_context_maps_cloud_independent_fields() {
        let mut eval = args(None);
        eval.backend = BackendModeArg::Cloud;
        eval.base_url = Some("https://cloud.example/v1".to_string());
        eval.model = Some("model-a".to_string());
        eval.embedding_path = Some(PathBuf::from("models/bge"));
        let context = eval_context(&eval, Some(PathBuf::from("u.db"))).expect("应构造成功");
        assert_eq!(
            context.backend,
            SandboxBackendChoice::Independent {
                kind: SandboxModelKind::Cloud,
                base_url: "https://cloud.example/v1".to_string(),
                model_id: "model-a".to_string(),
                embedding_model_path: Some(PathBuf::from("models/bge")),
            }
        );
    }

    /// 语料校验参数原样映射到评测层命令。
    #[test]
    fn eval_command_maps_corpus_verify() {
        let eval = args(Some(EvalCmd::Corpus(CorpusCmd::Verify {
            name: "lifebench".to_string(),
            language: Some("zh".to_string()),
        })));
        assert_eq!(
            eval_command(&eval),
            Some(EvalCommand::CorpusVerify {
                name: "lifebench".to_string(),
                language: Some("zh".to_string()),
            })
        );
    }

    /// 比较参数原样映射到评测层命令。
    #[test]
    fn eval_command_maps_compare() {
        let eval = args(Some(EvalCmd::Compare {
            left: "run-a".to_string(),
            right: "run-b".to_string(),
            output: Some(PathBuf::from("out/compare")),
            ignore_budget: false,
        }));
        assert_eq!(
            eval_command(&eval),
            Some(EvalCommand::Compare {
                left: "run-a".to_string(),
                right: "run-b".to_string(),
                output: Some(PathBuf::from("out/compare")),
                ignore_budget: false,
            })
        );
    }

    /// 规模测量参数原样映射到评测层命令。
    #[test]
    fn eval_command_maps_scale() {
        let eval = args(Some(EvalCmd::Scale {
            target: PathBuf::from("baseline"),
            label: Some("u10-y1".to_string()),
            cold_runs: 2,
            warm_runs: 6,
            query: vec!["q1".to_string(), "q2".to_string()],
            config: Some(PathBuf::from("override.toml")),
            output: Some(PathBuf::from("out/scale")),
        }));
        assert_eq!(
            eval_command(&eval),
            Some(EvalCommand::Scale {
                target: PathBuf::from("baseline"),
                label: Some("u10-y1".to_string()),
                cold_runs: 2,
                warm_runs: 6,
                queries: vec!["q1".to_string(), "q2".to_string()],
                config: Some(PathBuf::from("override.toml")),
                output: Some(PathBuf::from("out/scale")),
            })
        );
    }

    /// L2 重跑参数原样映射到评测层命令。
    #[test]
    fn eval_command_maps_l2_rerun() {
        let eval = args(Some(EvalCmd::L2Rerun {
            target: PathBuf::from("baseline"),
            config: Some(PathBuf::from("override.toml")),
            persona: Some("persona-1".to_string()),
            batch_by: BatchByArg::Session,
            batch_size: 20,
            output: Some(PathBuf::from("out/m4")),
        }));
        assert_eq!(
            eval_command(&eval),
            Some(EvalCommand::L2Rerun {
                target: PathBuf::from("baseline"),
                config: Some(PathBuf::from("override.toml")),
                persona: Some("persona-1".to_string()),
                batch_by: BatchBy::Session,
                batch_size: 20,
                output: Some(PathBuf::from("out/m4")),
            })
        );
    }

    /// 继承来源与独立配置参数互斥。
    #[test]
    fn eval_context_rejects_independent_options_in_inherit_mode() {
        let mut eval = args(None);
        eval.model = Some("model-a".to_string());
        let error = eval_context(&eval, Some(PathBuf::from("u.db"))).expect_err("应拒绝");
        assert!(matches!(&error, RamariaError::Validation { .. }));
    }

    /// 子命令不接受后端参数：后端来源只服务无子命令沙盒。
    #[test]
    fn eval_context_rejects_backend_options_with_subcommand() {
        let mut eval = args(Some(EvalCmd::Score {
            run_id: "r".to_string(),
            no_judge: false,
        }));
        eval.backend = BackendModeArg::Cloud;
        let error = eval_context(&eval, Some(PathBuf::from("u.db"))).expect_err("应拒绝");
        assert!(matches!(&error, RamariaError::Validation { .. }));
    }
}
