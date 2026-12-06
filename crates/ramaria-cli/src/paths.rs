//! crates/ramaria-cli/src/paths.rs - CLI 数据目录解析模块
//!
//! 设计特点:
//! - 数据库路径解析链固定为 `--db` > `RAMARIA_DB_PATH` > `RAMARIA_DATA_DIR` > `%APPDATA%`
//! - 环境变量值只做去空白判空，路径内容不做规范化（相对路径保留 CWD 语义）
//! - 目录可能尚不存在，解析阶段不创建、不校验文件系统
//! - 解析链耗尽返回可读配置错误，由入口统一映射退出码
//! - 不提供工作目录 `data/ramaria.db` 的兼容回退，也不输出告警

use std::path::{Path, PathBuf};

use ramaria_core::error::RamariaError;

/// 解析数据库文件路径（全局 `--db` 的填充来源）。
///
/// 参数:
/// - `explicit`: `--db` 显式值；`None` 表示未给出。
///
/// 返回:
/// - 成功时返回解析链选中的路径（相对路径保持原样，不规范化）。
/// - 解析链耗尽时返回配置错误（提示改用 `--db` 或 `RAMARIA_DATA_DIR`）。
///
/// 解析链（固定顺序，无兼容回退）:
/// 1. `--db` 显式值；
/// 2. `RAMARIA_DB_PATH` 环境变量；
/// 3. `RAMARIA_DATA_DIR` 目录下的 `ramaria.db`；
/// 4. `%APPDATA%\Ramaria\data\ramaria.db`。
///
/// 说明:
/// - 环境变量 trim 后为空视为未设置；
/// - `--db` 与 `RAMARIA_DB_PATH` 原样返回，不做 exe 目录重定位。
pub(crate) fn resolve_db_path(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    if let Some(value) = env_value("RAMARIA_DB_PATH") {
        return Ok(PathBuf::from(value));
    }
    if let Some(value) = env_value("RAMARIA_DATA_DIR") {
        return Ok(PathBuf::from(value).join("ramaria.db"));
    }
    if let Some(value) = env_value("APPDATA") {
        return Ok(PathBuf::from(value)
            .join("Ramaria")
            .join("data")
            .join("ramaria.db"));
    }
    Err(anyhow::Error::from(RamariaError::config(
        "无法确定数据库路径：未设置 --db / RAMARIA_DB_PATH / RAMARIA_DATA_DIR，且 APPDATA 不可用；\
         请用 --db 指定数据库文件，或设置 RAMARIA_DATA_DIR 数据目录",
    )))
}

/// 读取环境变量；trim 后为空时视为未设置。
///
/// 返回原始值（不 trim），仅用 trim 结果判断是否为空。
fn env_value(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}
