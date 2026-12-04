//! crates/ramaria-memory/src/recall/tests/mod.rs - 召回装配共用实现单元测试
//!
//! 设计特点:
//! - 位于 recall 模块内，经 use super::* 取用被测项（含私有项）
//! - 由 recall.rs 以 #[cfg(test)] mod tests; 收纳，与生产代码物理隔离
//! - 共享夹具（存储 / 配置 / 种子检索器）留在本文件，用例按域拆入子文件
use super::assemble::sort_results_by_layer_normalized;
use super::*;
use crate::bm25::DocId;
use crate::keyword::service::KeywordService;
use crate::retriever::{L1DocView, L2DocView, Retriever, SearchResult, UttDocView};
use crate::trace::{DropReason, RecallTrace, TraceChannel};
use ramaria_core::config::RamariaConfig;
use ramaria_core::traits::StorageBackend;
use ramaria_core::types::{MemoryL1, Persona, PersonaKind};
use std::sync::{Arc, RwLock};
use uuid::Uuid;

/// 用真实 SQLite（临时文件库）构造存储后端：召回只用到 touch_l1，无需 mock 全 trait。
async fn test_storage(tag: &str) -> Arc<dyn StorageBackend> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("系统时间应可读")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ramaria-recall-{tag}-{nanos}"));
    std::fs::create_dir_all(&dir).expect("临时目录创建应成功");
    let pool = ramaria_storage::database::init_pool(Some(dir.join("ramaria.db")))
        .await
        .expect("测试库初始化应成功");
    Arc::new(ramaria_storage::SqliteStorage::new(pool))
}

fn config() -> RamariaConfig {
    RamariaConfig::default()
}

fn seeded_retriever(summary: &str, persona_uid: &str) -> RwLock<Retriever> {
    let mut retriever = Retriever::new();
    retriever.index_l1(&L1DocView {
        evidence_notes: Vec::new(),
        id: Uuid::new_v4(),
        summary: summary.to_string(),
        keywords: Some("工作压力,加班".to_string()),
        persona_uid: Some(persona_uid.to_string()),
        created_at: 1_000,
        occurred_at: 1_000,
        salience: 0.8,
        last_accessed_at: None,
    });
    RwLock::new(retriever)
}

mod basic;
mod clock;
mod filtering;
mod persona;
mod quota;
mod touch;
mod trace;
