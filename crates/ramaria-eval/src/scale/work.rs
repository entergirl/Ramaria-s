//! crates/ramaria-eval/src/scale/work.rs - 规模测量的目标解析与工作副本
//!
//! 设计特点:
//! - 目标只读：目录取 `ramaria.db` / `config.toml`，文件取同目录配置
//! - 工作副本独立：库与配置复制到输出目录，源基线不被写入
//! - 两种取得方式：schema 一致时只修补副本迁移校验和；否则按当前 migration 重建后灌入
//! - 错误文案只带文件名或输出目录，不回显基线绝对路径

use std::path::{Path, PathBuf};

use ramaria_core::config::RamariaConfig;
use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_service::{Engine, EngineOptions};
use sha2::{Digest, Sha256, Sha384};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};

use super::probe::open_readonly;
use super::{WORK_CONFIG_FILE, WORK_DB_FILE, WORK_SOURCE_FILE};

/// 当前迁移文件的编译期字节（校验和按这份内容计算）。
const MIGRATION_SQL: &[u8] =
    include_bytes!("../../../ramaria-storage/migrations/20261206_v3.2_schema.sql");

/// 工作库的取得方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkDbMode {
    /// 源 schema 与当前一致：只修正副本的迁移校验和，库内容未重写。
    ChecksumPatch,
    /// 源 schema 不一致或修补失败：按当前 migration 重建后灌入数据。
    SchemaRebuild,
}

impl WorkDbMode {
    /// 产物中的稳定模式名。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ChecksumPatch => "checksum_patch",
            Self::SchemaRebuild => "schema_rebuild",
        }
    }

    /// 是否发生逐表重建。
    pub(crate) fn normalized(self) -> bool {
        matches!(self, Self::SchemaRebuild)
    }

    /// 是否修正过迁移校验和。
    pub(crate) fn checksum_patched(self) -> bool {
        matches!(self, Self::ChecksumPatch)
    }
}

/// 工作副本结果。
#[derive(Debug)]
pub(crate) struct WorkCopy {
    pub(crate) db: PathBuf,
    pub(crate) config: PathBuf,
    pub(crate) mode: WorkDbMode,
}

/// 解析后的目标路径与档位名。
#[derive(Debug)]
pub(crate) struct TargetPaths {
    pub(crate) db: PathBuf,
    pub(crate) config: PathBuf,
    pub(crate) label: String,
}

/// 解析目标：目录取其中 `ramaria.db` / `config.toml`，文件取同目录配置。
pub(crate) fn resolve_target(target: &Path, label: Option<&str>) -> RamariaResult<TargetPaths> {
    let metadata = std::fs::metadata(target)
        .map_err(|error| RamariaError::io("读取目标路径失败", Some(error)))?;

    let (db, config, default_label) = if metadata.is_dir() {
        let label = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        (
            target.join(WORK_DB_FILE),
            target.join(WORK_CONFIG_FILE),
            label,
        )
    } else {
        let label = target
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        (target.to_path_buf(), parent.join(WORK_CONFIG_FILE), label)
    };

    if !db.is_file() {
        return Err(RamariaError::validation(
            "目标库不存在（目录需含 ramaria.db，或直接指向库文件）",
        ));
    }

    let label = label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or(default_label);
    let label = if label.is_empty() {
        "scale".to_string()
    } else {
        label
    };

    Ok(TargetPaths { db, config, label })
}

/// 解析生效配置：给出覆盖文件时校验并替换，否则用目标目录配置。
///
/// 说明:
/// - 覆盖路径不存在或不是文件时返回 `Validation`，文案只带文件名；
/// - 未给覆盖时原样返回目标配置路径（文件本身可以缺失，装配按缺省配置运行）。
pub(crate) fn resolve_config(
    default: &Path,
    override_config: Option<&Path>,
) -> RamariaResult<PathBuf> {
    let Some(path) = override_config else {
        return Ok(default.to_path_buf());
    };
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "配置文件".to_string());
    Err(RamariaError::validation(format!(
        "配置文件不存在或不是文件: {name}"
    )))
}

/// 准备独立工作副本：按源库 schema 选择“校验和修补”或“逐表重建”。
///
/// 参数:
/// - `db`: 源库文件；
/// - `config`: 生效配置（目标目录配置或 `--config` 覆盖）；
/// - `work`: 工作目录（会先清空）；
/// - `schema_version`: 源库记录的 schema 版本，非当前版本直接走重建。
///
/// 返回:
/// - `mode = checksum_patch`: 副本库内容未重写，只更新 `_sqlx_migrations` 校验和；
/// - `mode = schema_rebuild`: 当前 migration 建空库后逐表灌入，源副本随后删除；
/// - 修补失败（迁移行数不为 1 或写入失败）时自动回退重建。
pub(crate) async fn prepare_work(
    db: &Path,
    config: &Path,
    work: &Path,
    schema_version: Option<i64>,
) -> RamariaResult<WorkCopy> {
    clear_work(work)?;

    if schema_version == Some(5) {
        let target = work.join(WORK_DB_FILE);
        copy_database(db, &target)?;
        let work_config = copy_config(config, work)?;
        if patch_checksum(&target).await {
            return Ok(WorkCopy {
                db: target,
                config: work_config,
                mode: WorkDbMode::ChecksumPatch,
            });
        }
        // 修补失败：清理后按重建路径重新复制，避免在可疑副本上继续。
        clear_work(work)?;
    }

    let source = work.join(WORK_SOURCE_FILE);
    copy_database(db, &source)?;
    let work_config = copy_config(config, work)?;
    let target = work.join(WORK_DB_FILE);
    normalize_work_db(&source, &target, &work_config).await?;
    Ok(WorkCopy {
        db: target,
        config: work_config,
        mode: WorkDbMode::SchemaRebuild,
    })
}

/// 清空并重建工作目录。
fn clear_work(work: &Path) -> RamariaResult<()> {
    if work.exists() {
        std::fs::remove_dir_all(work).map_err(|error| {
            RamariaError::io(format!("清理工作目录失败: {}", work.display()), Some(error))
        })?;
    }
    std::fs::create_dir_all(work).map_err(|error| {
        RamariaError::io(format!("创建工作目录失败: {}", work.display()), Some(error))
    })
}

/// 复制库主文件与可选的 WAL / SHM 旁文件。
fn copy_database(db: &Path, target: &Path) -> RamariaResult<()> {
    copy_file(db, target)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = sidecar_path(db, suffix);
        if sidecar.is_file() {
            copy_file(&sidecar, &sidecar_path(target, suffix))?;
        }
    }
    Ok(())
}

/// 复制配置到工作目录；源配置缺失时只返回目标路径。
fn copy_config(config: &Path, work: &Path) -> RamariaResult<PathBuf> {
    let work_config = work.join(WORK_CONFIG_FILE);
    if config.is_file() {
        copy_file(config, &work_config)?;
    }
    Ok(work_config)
}

/// 用当前迁移文件的编译期字节修正副本的迁移校验和。
///
/// 说明:
/// - 迁移表必须恰好一行，否则返回 `false` 由调用方回退重建；
/// - 校验和按 sqlx 的口径取 SHA-384；既有库记录的是 LF 行尾字节的摘要，
///   检出为 CRLF 后与编译期文件不一致，这里写入当前字节的摘要；
/// - 只改副本，源库保持只读。
async fn patch_checksum(db: &Path) -> bool {
    let options = SqliteConnectOptions::new().filename(db).foreign_keys(false);
    let mut conn = match SqliteConnection::connect_with(&options).await {
        Ok(conn) => conn,
        Err(_) => return false,
    };

    let rows: Result<i64, sqlx::Error> =
        sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
            .fetch_one(&mut conn)
            .await;
    let patched = match rows {
        Ok(1) => {
            let checksum = Sha384::digest(MIGRATION_SQL);
            match sqlx::query("UPDATE _sqlx_migrations SET checksum = ?1")
                .bind(checksum.as_slice())
                .execute(&mut conn)
                .await
            {
                Ok(result) => result.rows_affected() == 1,
                Err(_) => false,
            }
        }
        _ => false,
    };

    let _ = conn.close().await;
    patched
}

/// 读取源库的 `schema_version`（判空或非法时为 `None`）。
pub(crate) async fn read_schema_version(db: &Path) -> RamariaResult<Option<i64>> {
    let pool = open_readonly(db).await?;
    let value = sqlx::query_scalar::<_, String>(
        "SELECT value FROM schema_meta WHERE key = 'schema_version'",
    )
    .fetch_optional(&pool)
    .await
    .map_err(|error| RamariaError::Storage {
        context: "读取源库 schema 版本失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;
    pool.close().await;
    drop(pool);
    Ok(value.and_then(|value| value.trim().parse::<i64>().ok()))
}

/// 在当前 schema 的空库上灌入源副本的全部业务表。
///
/// 说明:
/// - 旧基线的 migration 校验和随 schema 单文件演进会漂移，装配入口会拒绝打开；
///   这里只改工作副本：先用当前 migration 建库，再按表复制数据行；
/// - `schema_meta` 与 `_sqlx_migrations` 保留新库自身记录，不复制旧值；
/// - 源副本在复制完成后删除，测量期间只剩规范化后的 `ramaria.db`。
pub(super) async fn normalize_work_db(
    source: &Path,
    target: &Path,
    config: &Path,
) -> RamariaResult<()> {
    let bootstrap = Engine::open_with(EngineOptions::new(target).with_config_path(config)).await?;
    if let Some(pool) = bootstrap.sqlite_pool() {
        pool.close().await;
    }
    drop(bootstrap);

    copy_rows(source, target).await?;

    for path in [
        source.to_path_buf(),
        sidecar_path(source, "-wal"),
        sidecar_path(source, "-shm"),
    ] {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(RamariaError::io("清理源副本失败", Some(error)));
            }
        }
    }
    Ok(())
}

/// 把 `source` 的业务表逐表复制到 `target`（目标已是当前 schema）。
async fn copy_rows(source: &Path, target: &Path) -> RamariaResult<()> {
    let options = SqliteConnectOptions::new()
        .filename(target)
        .foreign_keys(false);
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .map_err(|error| RamariaError::Storage {
            context: "打开规范化目标库失败".to_string(),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;

    sqlx::query("ATTACH DATABASE ?1 AS src")
        .bind(source.to_string_lossy().to_string())
        .execute(&mut conn)
        .await
        .map_err(|error| RamariaError::Storage {
            context: "挂载源副本失败".to_string(),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;

    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM src.sqlite_master \
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
           AND name NOT IN ('schema_meta', '_sqlx_migrations') \
         ORDER BY name",
    )
    .fetch_all(&mut conn)
    .await
    .map_err(|error| RamariaError::Storage {
        context: "列举源副本表失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;

    for table in tables {
        let ident = quote_identifier(&table);
        sqlx::query(&format!(
            "INSERT INTO main.{ident} SELECT * FROM src.{ident}"
        ))
        .execute(&mut conn)
        .await
        .map_err(|error| RamariaError::Storage {
            context: format!("复制表 {table} 失败"),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;
    }

    sqlx::query("DETACH DATABASE src")
        .execute(&mut conn)
        .await
        .map_err(|error| RamariaError::Storage {
            context: "卸载源副本失败".to_string(),
            source: Some(Box::new(error)),
            trace_id: None,
        })?;
    conn.close().await.map_err(|error| RamariaError::Storage {
        context: "关闭规范化目标库失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;
    Ok(())
}

/// SQLite 标识符加引号。
fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// 复制单个文件（错误文案只带文件名）。
fn copy_file(from: &Path, to: &Path) -> RamariaResult<()> {
    std::fs::copy(from, to).map_err(|error| {
        let name = from
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| "文件".to_string());
        RamariaError::io(format!("复制 {name} 失败"), Some(error))
    })?;
    Ok(())
}

/// 给库路径追加 WAL / SHM 后缀。
fn sidecar_path(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 读取可选文件；不存在返回 `None`。
pub(crate) fn read_optional(path: &Path) -> RamariaResult<Option<Vec<u8>>> {
    if !path.is_file() {
        return Ok(None);
    }
    std::fs::read(path)
        .map(Some)
        .map_err(|error| RamariaError::io("读取配置文件失败", Some(error)))
}

/// 解析配置；缺文件时用默认配置。
pub(crate) fn parse_config(bytes: Option<&[u8]>) -> RamariaResult<RamariaConfig> {
    let Some(bytes) = bytes else {
        return Ok(RamariaConfig::default());
    };
    let text = std::str::from_utf8(bytes).map_err(|error| RamariaError::Config {
        context: "config.toml 不是有效 UTF-8".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })?;
    toml::from_str(text).map_err(|error| RamariaError::Config {
        context: "解析 config.toml 失败".to_string(),
        source: Some(Box::new(error)),
        trace_id: None,
    })
}

/// 计算文件字节数与 SHA-256（流式读取，不整文件入内存）。
pub(super) fn file_bytes_and_sha(path: &Path) -> RamariaResult<(u64, String)> {
    use std::io::Read;

    let mut file = std::fs::File::open(path)
        .map_err(|error| RamariaError::io("打开目标库失败", Some(error)))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| RamariaError::io("读取目标库失败", Some(error)))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((total, format!("{:x}", hasher.finalize())))
}

/// 计算字节内容的 SHA-256。
pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}
