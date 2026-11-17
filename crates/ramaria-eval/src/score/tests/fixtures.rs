//! crates/ramaria-eval/src/score/tests/fixtures.rs - Ramaria 评测判分语气基线夹具
//!
//! 设计特点:
//! - 基线来源只走工作库：建人格登记行再写一行风格统计，与产品侧读法一致
//! - 逐题夹具的 persona 固定为 `lifebench-s1`，直接调用判分的用例共用一份映射
//! - 只写临时工作库，不触真实用户库与真实风格统计

use std::collections::BTreeMap;
use std::path::Path;

use ramaria_core::types::{
    Persona, PersonaKind, PersonaStyleStats, StyleRuleSource, StyleStatsStatus,
};

/// 逐题夹具的 persona 统一为 `lifebench-s1`，语气基线按该人格给一条规则。
pub(super) fn tone_references() -> BTreeMap<String, String> {
    BTreeMap::from([(
        "lifebench-s1".to_string(),
        "风格规则：回复很短，语气随意。".to_string(),
    )])
}

/// 在工作库路径上建库并写入一行风格统计（语气基线的唯一来源）。
///
/// 说明: 风格统计按 persona 外键引用 `personas.uid`，先建人格登记行再写统计。
pub(super) async fn write_style_stats(path: &Path, rule_text: &str) {
    std::fs::create_dir_all(path.parent().expect("工作库应有父目录")).expect("目录应可创建");
    let engine = ramaria_service::Engine::open(path)
        .await
        .expect("工作库应可装配");
    let persona = Persona::new(
        "lifebench-s1".to_string(),
        "lifebench-s1".to_string(),
        PersonaKind::Char,
        1,
        "local".to_string(),
    );
    engine
        .storage()
        .create_persona(&persona)
        .await
        .expect("人格登记应可写入");
    let stats = PersonaStyleStats::new(
        "lifebench-s1".to_string(),
        24,
        "{}".to_string(),
        1,
        Some(rule_text.to_string()),
        StyleRuleSource::Template,
        StyleStatsStatus::Ready,
    );
    engine
        .storage()
        .upsert_style_stats(&stats)
        .await
        .expect("风格统计应可写入");
}
