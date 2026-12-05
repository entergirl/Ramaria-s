//! crates/ramaria-storage/src/repo/traits.rs - PersonalityTrait / TraitEvidence CRUD
//!
//! 设计特点:
//! - 管理 L3 性格标签（三层模型：base/primary/accent）及其证据链
//! - save_trait 按主键分流：id > 0 原地更新该行，id == 0 插入新行
//! - 所有枚举解析失败时回退到合理默认值并记录 WARNING
//! - list_traits_by_persona 仅返回 active 状态的标签（System Prompt 构建用）
//! - list_traits_all_statuses_by_persona 返回全部状态（状态收敛与诊断用）

use crate::repo::StorageResultExt;
use crate::repo::parse_uuid_optional;
use ramaria_core::error::RamariaResult;
use ramaria_core::types::{
    EvidenceDirection, PersonalityTrait, PersonalityTraitHistory, TraitEvidence,
    TraitHistoryAction, TraitLayer, TraitSource, TraitStatus,
};
use sqlx::SqlitePool;

// 使用共享宏生成枚举解析函数，消除 4 个手写 match 链的重复
parse_enum_fallback!(
    parse_layer, TraitLayer, TraitLayer::Base, "personality_traits", "layer",
    "base"    => Base,
    "primary" => Primary,
    "accent"  => Accent,
);
parse_enum_fallback!(
    parse_trait_source, TraitSource, TraitSource::L1, "personality_traits", "source",
    "l1"       => L1,
    "event"    => Event,
    "manual"   => Manual,
    "inferred" => Inferred,
);
parse_enum_fallback!(
    parse_trait_status, TraitStatus, TraitStatus::Active, "personality_traits", "status",
    "active"     => Active,
    "candidate"  => Candidate,
    "deprecated" => Deprecated,
    "historical" => Historical,
);
parse_enum_fallback!(
    parse_history_action, TraitHistoryAction, TraitHistoryAction::Add, "personality_trait_history", "action",
    "add"       => Add,
    "update"    => Update,
    "deprecate" => Deprecate,
);
parse_enum_fallback!(
    parse_evidence_dir, EvidenceDirection, EvidenceDirection::Support, "trait_evidence", "direction",
    "support"    => Support,
    "contradict" => Contradict,
    "neutral"    => Neutral,
);

// =========================================================
// L3 性格标签
// =========================================================

#[derive(sqlx::FromRow)]
struct TraitRow {
    id: i64,
    persona_uid: String,
    layer: String,
    trait_label: String,
    meaning: String,
    not_meaning: Option<String>,
    trigger: Option<String>,
    suppress: Option<String>,
    related: Option<String>,
    seq: i64,
    source: String,
    ref_event_id: Option<i64>,
    ref_l1_id: Option<String>,
    confidence: f64,
    evidence: f64,
    consistency: f64,
    status: String,
    created_at: i64,
    updated_at: i64,
}

impl TraitRow {
    fn into_trait(self) -> RamariaResult<PersonalityTrait> {
        let ref_l1_id = parse_uuid_optional(&self.ref_l1_id, "personality_traits", "ref_l1_id")?;
        Ok(PersonalityTrait {
            id: self.id,
            persona_uid: self.persona_uid,
            layer: parse_layer(&self.layer),
            trait_label: self.trait_label,
            meaning: self.meaning,
            not_meaning: self.not_meaning,
            trigger: self.trigger,
            suppress: self.suppress,
            related: self.related,
            seq: self.seq as i32,
            source: parse_trait_source(&self.source),
            ref_event_id: self.ref_event_id,
            ref_l1_id,
            confidence: self.confidence,
            evidence: self.evidence,
            consistency: self.consistency,
            status: parse_trait_status(&self.status),
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// 保存性格标签：`id > 0` 原地更新该行，`id == 0` 插入新行。
///
/// 参数:
/// - `pool`: 连接池。
/// - `t`: 标签；`id > 0` 时按主键更新，`id == 0` 时主键由数据库分配。
///
/// 返回:
/// - 行主键；更新时为传入的 `t.id`，插入时为数据库回填值。
///
/// 说明:
/// - 更新不改写 `created_at`（保留首次落库时刻），其余业务字段整体覆盖。
pub async fn save_trait(pool: &SqlitePool, t: &PersonalityTrait) -> RamariaResult<i64> {
    if t.id > 0 {
        sqlx::query(
            "UPDATE personality_traits SET layer = ?, trait = ?, meaning = ?, not_meaning = ?,
             trigger = ?, suppress = ?, related = ?, seq = ?, source = ?, ref_event_id = ?,
             ref_l1_id = ?, confidence = ?, evidence = ?, consistency = ?, status = ?,
             updated_at = ? WHERE id = ?",
        )
        .bind(t.layer.as_str())
        .bind(&t.trait_label)
        .bind(&t.meaning)
        .bind(&t.not_meaning)
        .bind(&t.trigger)
        .bind(&t.suppress)
        .bind(&t.related)
        .bind(t.seq)
        .bind(t.source.as_str())
        .bind(t.ref_event_id)
        .bind(t.ref_l1_id.map(|u| u.to_string()))
        .bind(t.confidence)
        .bind(t.evidence)
        .bind(t.consistency)
        .bind(t.status.as_str())
        .bind(t.updated_at)
        .bind(t.id)
        .execute(pool)
        .await
        .storage_err("更新性格标签失败")?;
        return Ok(t.id);
    }

    sqlx::query_scalar::<_, i64>(
        "INSERT INTO personality_traits (persona_uid, layer, trait, meaning, not_meaning,
         trigger, suppress, related, seq, source, ref_event_id, ref_l1_id,
         confidence, evidence, consistency, status, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&t.persona_uid)
    .bind(t.layer.as_str())
    .bind(&t.trait_label)
    .bind(&t.meaning)
    .bind(&t.not_meaning)
    .bind(&t.trigger)
    .bind(&t.suppress)
    .bind(&t.related)
    .bind(t.seq)
    .bind(t.source.as_str())
    .bind(t.ref_event_id)
    .bind(t.ref_l1_id.map(|u| u.to_string()))
    .bind(t.confidence)
    .bind(t.evidence)
    .bind(t.consistency)
    .bind(t.status.as_str())
    .bind(t.created_at)
    .bind(t.updated_at)
    .fetch_one(pool)
    .await
    .storage_err("保存性格标签失败")
}

pub async fn list_traits_by_persona(
    pool: &SqlitePool,
    persona_uid: &str,
) -> RamariaResult<Vec<PersonalityTrait>> {
    let rows = sqlx::query_as::<_, TraitRow>(
        "SELECT id, persona_uid, layer, trait as trait_label, meaning, not_meaning, trigger, suppress,
         related, seq, source, ref_event_id, ref_l1_id, confidence, evidence, consistency,
         status, created_at, updated_at
         FROM personality_traits WHERE persona_uid = ? AND status = 'active' ORDER BY layer, seq"
    )    .bind(persona_uid).fetch_all(pool).await
        .storage_err("查询性格标签列表失败")?;
    rows.into_iter()
        .map(|r| r.into_trait())
        .collect::<RamariaResult<Vec<_>>>()
}

/// 按 persona 列举全部状态的性格标签（含候选 / 废弃 / 历史）。
///
/// 参数:
/// - `pool`: 连接池。
/// - `persona_uid`: 目标人格。
///
/// 返回:
/// - 该人格全部状态的标签，按 layer、seq 升序。
pub async fn list_traits_all_statuses_by_persona(
    pool: &SqlitePool,
    persona_uid: &str,
) -> RamariaResult<Vec<PersonalityTrait>> {
    let rows = sqlx::query_as::<_, TraitRow>(
        "SELECT id, persona_uid, layer, trait as trait_label, meaning, not_meaning, trigger, suppress,
         related, seq, source, ref_event_id, ref_l1_id, confidence, evidence, consistency,
         status, created_at, updated_at
         FROM personality_traits WHERE persona_uid = ? ORDER BY layer, seq",
    )
    .bind(persona_uid)
    .fetch_all(pool)
    .await
    .storage_err("查询性格标签列表失败")?;
    rows.into_iter()
        .map(|r| r.into_trait())
        .collect::<RamariaResult<Vec<_>>>()
}

/// 按 id 查询单条性格标签（不按 persona / status 过滤）。
///
/// 返回:
/// - `Ok(Some(trait))`: 标签存在；
/// - `Ok(None)`: 不存在。
pub async fn get_by_id(pool: &SqlitePool, id: i64) -> RamariaResult<Option<PersonalityTrait>> {
    let row = sqlx::query_as::<_, TraitRow>(
        "SELECT id, persona_uid, layer, trait as trait_label, meaning, not_meaning, trigger, suppress,
         related, seq, source, ref_event_id, ref_l1_id, confidence, evidence, consistency,
         status, created_at, updated_at
         FROM personality_traits WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .storage_err("查询性格标签失败")?;
    row.map(|r| r.into_trait()).transpose()
}

pub async fn update_confidence(
    pool: &SqlitePool,
    id: i64,
    confidence: f64,
    evidence: f64,
    consistency: f64,
) -> RamariaResult<()> {
    let now = ramaria_core::types::now_ms();
    sqlx::query("UPDATE personality_traits SET confidence = ?, evidence = ?, consistency = ?, updated_at = ? WHERE id = ?")
        .bind(confidence).bind(evidence).bind(consistency).bind(now).bind(id)
        .execute(pool).await
        .storage_err("更新性格置信度失败")?;
    Ok(())
}

pub async fn update_status(pool: &SqlitePool, id: i64, status: TraitStatus) -> RamariaResult<()> {
    let now = ramaria_core::types::now_ms();
    sqlx::query("UPDATE personality_traits SET status = ?, updated_at = ? WHERE id = ?")
        .bind(status.as_str())
        .bind(now)
        .bind(id)
        .execute(pool)
        .await
        .storage_err("更新性格状态失败")?;
    Ok(())
}

pub async fn update_source(pool: &SqlitePool, id: i64, source: TraitSource) -> RamariaResult<()> {
    let now = ramaria_core::types::now_ms();
    sqlx::query("UPDATE personality_traits SET source = ?, updated_at = ? WHERE id = ?")
        .bind(source.as_str())
        .bind(now)
        .bind(id)
        .execute(pool)
        .await
        .storage_err("更新性格来源失败")?;
    Ok(())
}

// =========================================================
// 性格证据链（trait_id/event_id 均为 i64）
// =========================================================

pub async fn save_evidence(pool: &SqlitePool, e: &TraitEvidence) -> RamariaResult<i64> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO trait_evidence (trait_id, event_id, direction, score, decay, created_at)
         VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(e.trait_id)
    .bind(e.event_id)
    .bind(e.direction.as_str())
    .bind(e.score)
    .bind(e.decay)
    .bind(e.created_at)
    .fetch_one(pool)
    .await
    .storage_err("保存证据失败")
}

pub async fn list_evidence_by_trait(
    pool: &SqlitePool,
    trait_id: i64,
) -> RamariaResult<Vec<TraitEvidence>> {
    #[derive(sqlx::FromRow)]
    struct EvRow {
        id: i64,
        trait_id: i64,
        event_id: i64,
        direction: String,
        score: f64,
        decay: f64,
        created_at: i64,
        /// 源事件发生时间（JOIN 投影；事件缺失时为 NULL）
        occurred_at: Option<i64>,
    }
    let rows = sqlx::query_as::<_, EvRow>(
        "SELECT id, trait_id, event_id, direction, score, decay, created_at,
         (SELECT e.start FROM memory_events e WHERE e.id = trait_evidence.event_id) AS occurred_at
         FROM trait_evidence WHERE trait_id = ? ORDER BY created_at DESC",
    )
    .bind(trait_id)
    .fetch_all(pool)
    .await
    .storage_err("查询证据列表失败")?;
    Ok(rows
        .into_iter()
        .map(|r| TraitEvidence {
            id: r.id,
            trait_id: r.trait_id,
            event_id: r.event_id,
            direction: parse_evidence_dir(&r.direction),
            score: r.score,
            decay: r.decay,
            created_at: r.created_at,
            occurred_at: r.occurred_at,
        })
        .collect())
}

/// 按事件读取关联证据及其特质（事件 → 画像反查）。
///
/// 口径:
/// - `trait_evidence JOIN personality_traits`，按证据分数降序、证据 id 降序；
/// - 证据引用的特质缺失时该行不返回（INNER JOIN）；
/// - 无证据返回空列表（非错误）。
pub async fn list_evidence_by_event(
    pool: &SqlitePool,
    event_id: i64,
) -> RamariaResult<Vec<(TraitEvidence, PersonalityTrait)>> {
    #[derive(sqlx::FromRow)]
    struct EvidenceWithTraitRow {
        id: i64,
        trait_id: i64,
        event_id: i64,
        direction: String,
        score: f64,
        decay: f64,
        created_at: i64,
        occurred_at: Option<i64>,
        persona_uid: String,
        layer: String,
        trait_label: String,
        meaning: String,
        not_meaning: Option<String>,
        trigger: Option<String>,
        suppress: Option<String>,
        related: Option<String>,
        seq: i64,
        source: String,
        ref_event_id: Option<i64>,
        ref_l1_id: Option<String>,
        confidence: f64,
        evidence: f64,
        consistency: f64,
        status: String,
        trait_created_at: i64,
        updated_at: i64,
    }

    let rows = sqlx::query_as::<_, EvidenceWithTraitRow>(
        "SELECT ev.id, ev.trait_id, ev.event_id, ev.direction, ev.score, ev.decay,
         ev.created_at,
         (SELECT e.start FROM memory_events e WHERE e.id = ev.event_id) AS occurred_at,
         t.persona_uid, t.layer, t.trait AS trait_label, t.meaning, t.not_meaning,
         t.trigger, t.suppress, t.related, t.seq, t.source, t.ref_event_id, t.ref_l1_id,
         t.confidence, t.evidence, t.consistency, t.status,
         t.created_at AS trait_created_at, t.updated_at
         FROM trait_evidence ev
         JOIN personality_traits t ON t.id = ev.trait_id
         WHERE ev.event_id = ?
         ORDER BY ev.score DESC, ev.id DESC",
    )
    .bind(event_id)
    .fetch_all(pool)
    .await
    .storage_err("查询事件关联证据失败")?;

    rows.into_iter()
        .map(|r| {
            let ref_l1_id = parse_uuid_optional(&r.ref_l1_id, "personality_traits", "ref_l1_id")?;
            Ok((
                TraitEvidence {
                    id: r.id,
                    trait_id: r.trait_id,
                    event_id: r.event_id,
                    direction: parse_evidence_dir(&r.direction),
                    score: r.score,
                    decay: r.decay,
                    created_at: r.created_at,
                    occurred_at: r.occurred_at,
                },
                PersonalityTrait {
                    id: r.trait_id,
                    persona_uid: r.persona_uid,
                    layer: parse_layer(&r.layer),
                    trait_label: r.trait_label,
                    meaning: r.meaning,
                    not_meaning: r.not_meaning,
                    trigger: r.trigger,
                    suppress: r.suppress,
                    related: r.related,
                    seq: r.seq as i32,
                    source: parse_trait_source(&r.source),
                    ref_event_id: r.ref_event_id,
                    ref_l1_id,
                    confidence: r.confidence,
                    evidence: r.evidence,
                    consistency: r.consistency,
                    status: parse_trait_status(&r.status),
                    created_at: r.trait_created_at,
                    updated_at: r.updated_at,
                },
            ))
        })
        .collect::<RamariaResult<Vec<_>>>()
}

// =========================================================
// 画像变更历史（personality_trait_history，只追加）
// =========================================================

/// 追加一条画像变更历史。
/// 参数:
/// - `h`: 历史条目；`id` 由数据库回填，调用方传入 0。
///
/// 返回:
/// - 新行 INTEGER 主键。
pub async fn append_history(pool: &SqlitePool, h: &PersonalityTraitHistory) -> RamariaResult<i64> {
    sqlx::query_scalar::<_, i64>(
        "INSERT INTO personality_trait_history
         (persona_uid, trait_id, action, layer, category, trait, status,
          confidence, evidence_delta, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&h.persona_uid)
    .bind(h.trait_id)
    .bind(h.action.as_str())
    .bind(h.layer.as_str())
    .bind(&h.category)
    .bind(&h.trait_label)
    .bind(h.status.as_str())
    .bind(h.confidence)
    .bind(h.evidence_delta)
    .bind(h.created_at)
    .fetch_one(pool)
    .await
    .storage_err("保存画像历史失败")
}

/// 按人格读取画像变更历史（时间倒序，同一时间按写入顺序倒序）。
pub async fn list_history_by_persona(
    pool: &SqlitePool,
    persona_uid: &str,
) -> RamariaResult<Vec<PersonalityTraitHistory>> {
    #[derive(sqlx::FromRow)]
    struct HistoryRow {
        id: i64,
        persona_uid: String,
        trait_id: i64,
        action: String,
        layer: String,
        category: Option<String>,
        trait_label: String,
        status: String,
        confidence: f64,
        evidence_delta: f64,
        created_at: i64,
    }
    let rows = sqlx::query_as::<_, HistoryRow>(
        "SELECT id, persona_uid, trait_id, action, layer, category, trait AS trait_label,
         status, confidence, evidence_delta, created_at
         FROM personality_trait_history WHERE persona_uid = ?
         ORDER BY created_at DESC, id DESC",
    )
    .bind(persona_uid)
    .fetch_all(pool)
    .await
    .storage_err("查询画像历史失败")?;
    Ok(rows
        .into_iter()
        .map(|r| PersonalityTraitHistory {
            id: r.id,
            persona_uid: r.persona_uid,
            trait_id: r.trait_id,
            action: parse_history_action(&r.action),
            layer: parse_layer(&r.layer),
            category: r.category,
            trait_label: r.trait_label,
            status: parse_trait_status(&r.status),
            confidence: r.confidence,
            evidence_delta: r.evidence_delta,
            created_at: r.created_at,
        })
        .collect())
}

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;
