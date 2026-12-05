//! crates/ramaria-storage/src/backend/crud.rs - Ramaria 存储后端 StoreCrud 实现模块
//!
//! 设计特点:
//! - 实现 `StoreCrud`：会话、消息、L1 摘要、L2 事件与关系、人物事实、风格统计、L3 性格与证据、示例、话语块、聚类快照、关键词池
//! - 纯代理：调用转发到 `repo` 对应子模块，SQL 逻辑集中在一处
//! - 个别方法显式覆写为高效实现（SQL 分页、GROUP BY 聚合计数、幂等写入、条件 UPDATE）
//! - 所有可恢复错误由 repo 层统一转换为 RamariaError::Storage

use std::collections::HashMap;

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_core::keyword::{KeywordPoolRow, PendingAliasRow};
use ramaria_core::traits::{KeywordSearchHit, ProactiveDeliveryPair, StoreCrud};
use ramaria_core::types::{
    AttachmentStatus, ChannelBinding, ClusterSnapshot, EventBatchWrite, EventRelation, EventSource,
    MemoryEvent, MemoryL1, Message, MessageAttachment, Persona, PersonaEventAggregate,
    PersonaExample, PersonaFact, PersonaStyleStats, PersonalityTrait, PersonalityTraitHistory,
    ProfileField, Session, SessionMember, StickerAsset, TraitEvidence, TraitSource, TraitStatus,
    UttBlock,
};
use uuid::Uuid;

use super::SqliteStorage;
use crate::repo;

#[async_trait::async_trait]
impl StoreCrud for SqliteStorage {
    // =========================================================
    // Session 管理（会话生命周期）
    // =========================================================
    async fn create_session(&self, persona_uid: Option<&str>) -> RamariaResult<Session> {
        repo::sessions::create(&self.pool, persona_uid).await
    }
    async fn close_session(&self, session_id: Uuid) -> RamariaResult<()> {
        repo::sessions::close(&self.pool, session_id).await
    }
    async fn get_session(&self, session_id: Uuid) -> RamariaResult<Option<Session>> {
        repo::sessions::get(&self.pool, session_id).await
    }
    async fn list_active_sessions(&self) -> RamariaResult<Vec<Session>> {
        repo::sessions::list_active(&self.pool).await
    }
    async fn list_sessions(&self) -> RamariaResult<Vec<Session>> {
        repo::sessions::list_all(&self.pool).await
    }
    async fn delete_session(&self, session_id: Uuid) -> RamariaResult<()> {
        repo::sessions::delete(&self.pool, session_id).await
    }
    /// 覆写为事务内按外键依赖顺序显式删除各关联表（消息/utt 块/L1/反馈/示例）。
    async fn delete_session_cascade(&self, session_id: Uuid) -> RamariaResult<()> {
        repo::sessions::delete_cascade(&self.pool, session_id).await
    }
    async fn bind_session_persona_uid(
        &self,
        session_id: Uuid,
        persona_uid: &str,
    ) -> RamariaResult<()> {
        repo::sessions::bind_persona_uid(&self.pool, session_id, persona_uid).await
    }
    async fn create_session_in_channel(
        &self,
        persona_uid: Option<&str>,
        channel: &str,
        external_ref: Option<&str>,
    ) -> RamariaResult<Session> {
        repo::sessions::create_in_channel(&self.pool, persona_uid, channel, external_ref).await
    }
    /// 覆写为按给定开始时间写入（历史语料还原会话时间线）。
    async fn create_session_in_channel_at(
        &self,
        persona_uid: Option<&str>,
        channel: &str,
        external_ref: Option<&str>,
        started_at: i64,
    ) -> RamariaResult<Session> {
        repo::sessions::create_in_channel_at(
            &self.pool,
            persona_uid,
            channel,
            external_ref,
            started_at,
        )
        .await
    }
    async fn find_active_session_by_channel(
        &self,
        channel: &str,
        external_ref: Option<&str>,
    ) -> RamariaResult<Option<Session>> {
        repo::sessions::find_active_by_channel(&self.pool, channel, external_ref).await
    }
    async fn close_session_if_active(&self, session_id: Uuid) -> RamariaResult<bool> {
        repo::sessions::close_if_active(&self.pool, session_id).await
    }
    /// 覆写为事务内批量 upsert（同键冲突合并，不重复插入）。
    async fn upsert_session_members(&self, members: &[SessionMember]) -> RamariaResult<()> {
        repo::session_members::upsert_batch(&self.pool, members).await
    }
    /// 覆写为按会话行列查询（首见时间升序）。
    async fn list_session_members(&self, session_id: Uuid) -> RamariaResult<Vec<SessionMember>> {
        repo::session_members::list_by_session(&self.pool, session_id).await
    }
    /// 覆写为 EXISTS / NOT EXISTS 联合过滤查询（缺失 L1 的已关闭会话候选）。
    async fn list_closed_sessions_missing_l1(&self, limit: u32) -> RamariaResult<Vec<Uuid>> {
        repo::sessions::list_closed_missing_l1(&self.pool, limit).await
    }
    /// 覆写为 `COUNT(*)`（与候选列表同口径）。
    async fn count_closed_sessions_missing_l1(&self) -> RamariaResult<u64> {
        repo::sessions::count_closed_missing_l1(&self.pool).await
    }
    /// 覆写为 `UPDATE` 推进已读时间（幂等：未命中会话静默成功）。
    async fn mark_session_read(&self, session_id: Uuid, at_ms: i64) -> RamariaResult<()> {
        repo::sessions::mark_read(&self.pool, session_id, at_ms).await
    }
    /// 覆写为 `(channel, external_ref)` upsert（首建写入时间、更新保持 created_at）。
    async fn upsert_channel_binding(
        &self,
        channel: &str,
        external_ref: &str,
        persona_uid: Option<&str>,
        enabled: bool,
        allow_proactive: bool,
    ) -> RamariaResult<ChannelBinding> {
        repo::channel_bindings::upsert(
            &self.pool,
            channel,
            external_ref,
            persona_uid,
            enabled,
            allow_proactive,
        )
        .await
    }
    /// 覆写为按键精确查询。
    async fn get_channel_binding(
        &self,
        channel: &str,
        external_ref: &str,
    ) -> RamariaResult<Option<ChannelBinding>> {
        repo::channel_bindings::find(&self.pool, channel, external_ref).await
    }
    /// 覆写为按 `channel / external_ref` 排序的全量列表。
    async fn list_channel_bindings(&self) -> RamariaResult<Vec<ChannelBinding>> {
        repo::channel_bindings::list_all(&self.pool).await
    }
    /// 覆写为幂等删除（未命中行静默成功）。
    async fn delete_channel_binding(&self, channel: &str, external_ref: &str) -> RamariaResult<()> {
        repo::channel_bindings::delete(&self.pool, channel, external_ref).await
    }

    // =========================================================
    // Message（L0 原始消息）
    // =========================================================
    async fn save_message(&self, message: &Message) -> RamariaResult<()> {
        repo::messages::save(&self.pool, message).await
    }
    async fn list_messages(&self, session_id: Uuid) -> RamariaResult<Vec<Message>> {
        repo::messages::list_by_session(&self.pool, session_id).await
    }
    /// 覆写为 rowid 区间 SQL（起止端点缺失或跨会话时为空）。
    async fn list_messages_between(
        &self,
        session_id: Uuid,
        start_msg_id: Uuid,
        end_msg_id: Uuid,
    ) -> RamariaResult<Vec<Message>> {
        repo::messages::list_between(&self.pool, session_id, start_msg_id, end_msg_id).await
    }
    /// 覆写为按 id 精确查询（单行）。
    async fn get_message(&self, id: Uuid) -> RamariaResult<Option<Message>> {
        repo::messages::get(&self.pool, id).await
    }
    /// 覆写为高效 SQL 分页（`ORDER BY created_at DESC LIMIT ? OFFSET ?`）。
    async fn list_messages_paginated(
        &self,
        session_id: Uuid,
        limit: i64,
        offset: i64,
    ) -> RamariaResult<Vec<Message>> {
        repo::messages::list_by_session_paginated(&self.pool, session_id, limit, offset).await
    }
    /// 覆写为游标 SQL（同毫秒按 id 文本降序，严格早于游标）。
    async fn list_messages_before(
        &self,
        session_id: Uuid,
        before_ms: i64,
        before_id: Option<&str>,
        limit: i64,
    ) -> RamariaResult<Vec<Message>> {
        repo::messages::list_before(&self.pool, session_id, before_ms, before_id, limit).await
    }
    async fn list_messages_by_persona(&self, persona_uid: &str) -> RamariaResult<Vec<Message>> {
        repo::messages::list_by_persona(&self.pool, persona_uid).await
    }
    /// 覆写为高效 SQL 分页（`ORDER BY created_at DESC LIMIT ? OFFSET ?`）。
    async fn list_messages_by_persona_paginated(
        &self,
        persona_uid: &str,
        limit: i64,
        offset: i64,
    ) -> RamariaResult<Vec<Message>> {
        repo::messages::list_by_persona_paginated(&self.pool, persona_uid, limit, offset).await
    }
    async fn get_last_message_time(&self, session_id: Uuid) -> RamariaResult<Option<i64>> {
        repo::messages::get_last_message_time(&self.pool, session_id).await
    }
    /// 覆写为 sessions/messages 联合查询（主动对话调度的空闲门禁）。
    async fn last_message_time_by_persona(&self, persona_uid: &str) -> RamariaResult<Option<i64>> {
        repo::sessions::last_message_time_by_persona(&self.pool, persona_uid).await
    }
    /// 覆写为 messages/sessions 联合查询（主动对话退避的回应检测）。
    async fn last_user_message_time_by_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Option<i64>> {
        repo::messages::last_user_message_time_by_persona(&self.pool, persona_uid).await
    }
    /// 覆写为 EXISTS 查询（主动对话人格解锁判定）。
    async fn has_local_user_message_by_persona(&self, persona_uid: &str) -> RamariaResult<bool> {
        repo::messages::has_local_user_message_by_persona(&self.pool, persona_uid).await
    }
    /// 覆写为 `SELECT MAX(created_at)` 查询（主动对话事件后会话静默判定）。
    async fn last_message_time_by_session(&self, session_id: Uuid) -> RamariaResult<Option<i64>> {
        repo::messages::last_message_time_by_session(&self.pool, session_id).await
    }
    /// 覆写为窗口内用户消息时间戳查询（主动对话活跃时段统计）。
    async fn list_user_message_times_since(
        &self,
        persona_uid: &str,
        since_ms: i64,
    ) -> RamariaResult<Vec<i64>> {
        repo::messages::list_user_message_times_since(&self.pool, persona_uid, since_ms).await
    }
    /// 覆写为按消息级 persona 归属的时间戳窗口查询（人格活跃曲线统计）。
    async fn list_persona_message_times_since(
        &self,
        persona_uid: &str,
        since_ms: i64,
    ) -> RamariaResult<Vec<i64>> {
        repo::messages::list_persona_message_times_since(&self.pool, persona_uid, since_ms).await
    }
    /// 覆写为"主动投递 + 窗口内首条本地用户回应"配对查询（主动对话数值基线统计）。
    async fn list_proactive_delivery_pairs(
        &self,
        persona_uid: &str,
        response_window_ms: i64,
    ) -> RamariaResult<Vec<ProactiveDeliveryPair>> {
        repo::messages::list_proactive_delivery_pairs(&self.pool, persona_uid, response_window_ms)
            .await
    }
    async fn count_messages(&self, session_id: Uuid) -> RamariaResult<u32> {
        repo::messages::count_by_session(&self.pool, session_id).await
    }
    /// 覆写为单条 GROUP BY 聚合（会话列表一次取回全部计数，替代逐会话 COUNT）。
    async fn count_messages_by_session(&self) -> RamariaResult<HashMap<Uuid, u32>> {
        repo::messages::count_by_sessions(&self.pool).await
    }
    /// 覆写为单条 GROUP BY 聚合（会话列表与托盘徽标一次取回全部未读数）。
    async fn list_unread_counts(&self) -> RamariaResult<HashMap<Uuid, u32>> {
        repo::messages::list_unread_counts(&self.pool).await
    }
    /// 覆写为单条窗口函数查询（会话列表一次取回各会话最后一条可见消息）。
    async fn list_last_visible_messages(&self) -> RamariaResult<HashMap<Uuid, Message>> {
        repo::messages::list_last_visible_messages(&self.pool).await
    }
    /// 覆写为指纹精确查询（外部入口回流去重）。
    async fn find_message_by_fingerprint(
        &self,
        fingerprint: &str,
    ) -> RamariaResult<Option<Message>> {
        repo::messages::find_by_fingerprint(&self.pool, fingerprint).await
    }
    /// 覆写为按 (session, 平台消息 ID) 单行查询（社交通道撤回定位）。
    async fn find_message_by_platform_id(
        &self,
        session_id: Uuid,
        platform_message_id: &str,
    ) -> RamariaResult<Option<Message>> {
        repo::messages::find_by_platform_id(&self.pool, session_id, platform_message_id).await
    }
    /// 覆写为条件 UPDATE（仅未撤回行，幂等；返回受影响行数）。
    async fn mark_message_recalled(
        &self,
        session_id: Uuid,
        platform_message_id: &str,
        recalled_at: i64,
    ) -> RamariaResult<u64> {
        repo::messages::mark_recalled(&self.pool, session_id, platform_message_id, recalled_at)
            .await
    }
    /// 覆写为条件 UPDATE（仅未撤回行，幂等）。
    async fn mark_message_recalled_by_id(
        &self,
        message_id: Uuid,
        recalled_at: i64,
    ) -> RamariaResult<bool> {
        repo::messages::mark_recalled_by_id(&self.pool, message_id, recalled_at).await
    }
    /// 覆写为 EXISTS 查询（撤回处理的上下文判定）。
    async fn has_assistant_message_after(
        &self,
        session_id: Uuid,
        after_ms: i64,
    ) -> RamariaResult<bool> {
        repo::messages::has_assistant_message_after(&self.pool, session_id, after_ms).await
    }
    /// 覆写为跨会话按通道取去重键（外部对话重复提交去重）。
    async fn list_message_keys_by_channel_ref(
        &self,
        channel: &str,
        external_ref: Option<&str>,
    ) -> RamariaResult<Vec<ramaria_core::types::MessageKey>> {
        repo::messages::list_keys_by_channel_ref(&self.pool, channel, external_ref).await
    }
    /// 覆写为事务内批量写入（id 由数据库分配）。
    async fn insert_message_attachments(
        &self,
        attachments: &[MessageAttachment],
    ) -> RamariaResult<()> {
        repo::attachments::insert_batch(&self.pool, attachments).await
    }
    /// 覆写为按会话扫描 pending 附件（JOIN messages，id 升序）。
    async fn list_pending_attachments_by_session(
        &self,
        session_id: Uuid,
        limit: u32,
    ) -> RamariaResult<Vec<MessageAttachment>> {
        repo::attachments::list_pending_by_session(&self.pool, session_id, limit).await
    }
    /// 覆写为按消息分片 IN 查询（单片不超过 500 个）。
    async fn list_attachments_by_messages(
        &self,
        message_ids: &[Uuid],
    ) -> RamariaResult<Vec<MessageAttachment>> {
        repo::attachments::list_by_messages(&self.pool, message_ids).await
    }
    /// 覆写为按 md5 回填全部 pending 行为 done（返回受影响行数）。
    async fn fill_attachment_done_by_md5(
        &self,
        md5: &str,
        description: &str,
        description_model: &str,
    ) -> RamariaResult<u64> {
        repo::attachments::fill_done_by_md5(&self.pool, md5, description, description_model).await
    }
    /// 覆写为单行置 done（md5 缺失的兜底路径）。
    async fn mark_attachment_done(
        &self,
        id: i64,
        description: &str,
        description_model: &str,
    ) -> RamariaResult<()> {
        repo::attachments::mark_done(&self.pool, id, description, description_model).await
    }
    /// 覆写为单行状态迁移（description 不改动）。
    async fn mark_attachment_status(&self, id: i64, status: AttachmentStatus) -> RamariaResult<()> {
        repo::attachments::mark_status(&self.pool, id, status).await
    }
    /// 覆写为按 md5 取最近 done 描述（理解去重复用）。
    async fn find_attachment_description_by_md5(
        &self,
        md5: &str,
    ) -> RamariaResult<Option<(String, String)>> {
        repo::attachments::find_done_description_by_md5(&self.pool, md5).await
    }
    /// 覆写为全库按状态扫描（id 升序，limit 0 = 不限）。
    async fn list_all_pending_attachments(
        &self,
        limit: u32,
    ) -> RamariaResult<Vec<MessageAttachment>> {
        repo::attachments::list_all_pending(&self.pool, limit).await
    }
    /// 覆写为全库按状态扫描（id 升序，limit 0 = 不限）。
    async fn list_all_skipped_attachments(
        &self,
        limit: u32,
    ) -> RamariaResult<Vec<MessageAttachment>> {
        repo::attachments::list_all_skipped(&self.pool, limit).await
    }
    /// 覆写为单行状态重置（可选修正 source_ref）。
    async fn reset_attachment_for_rescan(
        &self,
        id: i64,
        source_ref: Option<&str>,
    ) -> RamariaResult<()> {
        repo::attachments::reset_for_rescan(&self.pool, id, source_ref).await
    }
    /// 覆写为 `COUNT(*)` 统计待处理附件。
    async fn count_pending_attachments(&self) -> RamariaResult<u64> {
        repo::attachments::count_by_status(&self.pool, AttachmentStatus::Pending).await
    }
    /// 覆写为 `COUNT(*)` 统计跳过附件。
    async fn count_skipped_attachments(&self) -> RamariaResult<u64> {
        repo::attachments::count_by_status(&self.pool, AttachmentStatus::Skipped).await
    }

    // =========================================================
    // Memory L1（单次会话摘要）
    // =========================================================
    async fn save_memory_l1(&self, memory: &MemoryL1) -> RamariaResult<()> {
        repo::memory_l1::save(&self.pool, memory).await
    }
    async fn list_memory_l1(&self, session_id: Uuid) -> RamariaResult<Vec<MemoryL1>> {
        repo::memory_l1::list_by_session(&self.pool, session_id).await
    }
    async fn get_memory_l1(&self, id: Uuid) -> RamariaResult<Option<MemoryL1>> {
        repo::memory_l1::get(&self.pool, id).await
    }
    async fn mark_l1_absorbed(&self, l1_ids: &[Uuid]) -> RamariaResult<()> {
        repo::memory_l1::mark_absorbed(&self.pool, l1_ids).await
    }
    async fn touch_l1(&self, l1_ids: &[Uuid], now_ms: i64) -> RamariaResult<()> {
        repo::memory_l1::touch(&self.pool, l1_ids, now_ms).await
    }
    async fn delete_memory_l1_by_session(&self, session_id: Uuid) -> RamariaResult<usize> {
        repo::memory_l1::delete_by_session(&self.pool, session_id).await
    }
    async fn list_unabsorbed_l1(&self, persona_uid: &str) -> RamariaResult<Vec<MemoryL1>> {
        repo::memory_l1::list_unabsorbed(&self.pool, persona_uid).await
    }

    async fn list_unabsorbed_l1_unbound(&self) -> RamariaResult<Vec<MemoryL1>> {
        repo::memory_l1::list_unabsorbed_unbound(&self.pool).await
    }

    async fn assign_l1_persona_uid(
        &self,
        l1_ids: &[Uuid],
        persona_uid: &str,
    ) -> RamariaResult<usize> {
        repo::memory_l1::assign_persona_uid(&self.pool, l1_ids, persona_uid).await
    }
    async fn list_recent_l1_by_persona(
        &self,
        persona_uid: &str,
        limit: u32,
    ) -> RamariaResult<Vec<MemoryL1>> {
        repo::memory_l1::list_recent_by_persona(&self.pool, persona_uid, limit).await
    }

    // =========================================================
    // Persona（人格注册）
    // =========================================================
    async fn create_persona(&self, persona: &Persona) -> RamariaResult<i64> {
        repo::personas::create(&self.pool, persona).await
    }
    async fn get_persona_by_uid(&self, uid: &str) -> RamariaResult<Option<Persona>> {
        repo::personas::get_by_uid(&self.pool, uid).await
    }
    async fn list_personas(&self) -> RamariaResult<Vec<Persona>> {
        repo::personas::list_all(&self.pool).await
    }
    async fn update_persona(
        &self,
        uid: &str,
        name: &str,
        avatar: Option<&str>,
        config: Option<&str>,
        description: Option<&str>,
    ) -> RamariaResult<()> {
        repo::personas::update(&self.pool, uid, name, avatar, config, description).await
    }

    // =========================================================
    // Memory Events（L2 事件层）
    // =========================================================
    async fn save_event(&self, event: &MemoryEvent) -> RamariaResult<i64> {
        repo::events::save_event(&self.pool, event).await
    }
    async fn get_event(&self, id: i64) -> RamariaResult<Option<MemoryEvent>> {
        repo::events::get(&self.pool, id).await
    }
    async fn list_events_by_persona(
        &self,
        persona_uid: &str,
        offset: i64,
        limit: i64,
    ) -> RamariaResult<Vec<MemoryEvent>> {
        repo::events::list_events_by_persona(&self.pool, persona_uid, offset, limit).await
    }
    /// 覆写为 `SELECT COUNT(*)`（事件浏览的分页总数）。
    async fn count_events_by_persona(&self, persona_uid: &str) -> RamariaResult<u64> {
        repo::events::count_by_persona(&self.pool, persona_uid).await
    }
    async fn list_unabsorbed_events(&self, persona_uid: &str) -> RamariaResult<Vec<MemoryEvent>> {
        repo::events::list_unabsorbed_events(&self.pool, persona_uid).await
    }

    /// 覆写为显著性门槛 + 时间窗查询（主动对话高显著事件源）。
    async fn list_events_by_salience(
        &self,
        persona_uid: &str,
        since_ms: i64,
        min_salience: f64,
        limit: u32,
    ) -> RamariaResult<Vec<MemoryEvent>> {
        repo::events::list_events_by_salience(
            &self.pool,
            persona_uid,
            since_ms,
            min_salience,
            limit,
        )
        .await
    }

    /// 覆写为时间窗查询（主动对话未了结事件 / 时间节点 / 行为规则情境源）。
    async fn list_events_since(
        &self,
        persona_uid: &str,
        since_ms: i64,
        limit: u32,
    ) -> RamariaResult<Vec<MemoryEvent>> {
        repo::events::list_events_since(&self.pool, persona_uid, since_ms, limit).await
    }

    async fn mark_events_absorbed(&self, event_ids: &[i64]) -> RamariaResult<()> {
        repo::events::mark_absorbed(&self.pool, event_ids).await
    }

    async fn aggregate_persona_event_priors(
        &self,
        exclude_persona_uid: &str,
    ) -> RamariaResult<Vec<PersonaEventAggregate>> {
        repo::events::aggregate_persona_event_priors(&self.pool, exclude_persona_uid).await
    }

    // =========================================================
    // Event Relations（事件关系）+ Event Sources（事件溯源）
    // =========================================================
    async fn save_event_relation(&self, rel: &EventRelation) -> RamariaResult<i64> {
        repo::events::save_relation(&self.pool, rel).await
    }

    async fn list_event_relations_by_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<EventRelation>> {
        repo::events::list_relations_by_persona(&self.pool, persona_uid).await
    }

    async fn save_event_source(
        &self,
        event_id: i64,
        l1_id: Uuid,
        weight: f64,
    ) -> RamariaResult<()> {
        repo::events::save_source(&self.pool, event_id, l1_id, weight).await
    }

    /// 单事务写入事件批次（事件 + 来源 + 关系 + L1 吸收标记）。
    async fn save_event_batch(&self, batch: &EventBatchWrite) -> RamariaResult<Vec<i64>> {
        repo::events::save_event_batch(&self.pool, batch).await
    }

    async fn list_event_sources_by_event(&self, event_id: i64) -> RamariaResult<Vec<EventSource>> {
        repo::events::list_sources_by_event(&self.pool, event_id).await
    }

    /// 覆写为批量映射查询（event_sources → memory_l1.session_id）。
    async fn list_event_session_map(&self, event_ids: &[i64]) -> RamariaResult<HashMap<i64, Uuid>> {
        repo::events::list_session_map(&self.pool, event_ids).await
    }

    // =========================================================
    // Persona Facts（人物事实）
    // =========================================================
    async fn save_fact(&self, fact: &PersonaFact) -> RamariaResult<i64> {
        repo::facts::save(&self.pool, fact).await
    }
    async fn list_facts_by_persona(
        &self,
        persona_uid: &str,
        field: ProfileField,
    ) -> RamariaResult<Vec<PersonaFact>> {
        repo::facts::list_by_persona(&self.pool, persona_uid, field).await
    }
    /// 使用 GROUP BY 单查询替代 N+1 循环。
    async fn count_all_facts_for_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<(ProfileField, usize)>> {
        repo::facts::count_by_persona_grouped(&self.pool, persona_uid).await
    }
    async fn list_active_facts_by_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<PersonaFact>> {
        repo::facts::list_active_by_persona(&self.pool, persona_uid).await
    }
    async fn list_active_facts_by_field(
        &self,
        persona_uid: &str,
        field: ProfileField,
    ) -> RamariaResult<Vec<PersonaFact>> {
        repo::facts::list_active_by_field(&self.pool, persona_uid, field).await
    }
    async fn list_all_facts_by_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<PersonaFact>> {
        repo::facts::list_all_by_persona(&self.pool, persona_uid).await
    }
    async fn get_fact_by_id(&self, id: i64) -> RamariaResult<Option<PersonaFact>> {
        repo::facts::get_by_id(&self.pool, id).await
    }
    async fn save_fact_with_version(
        &self,
        old: &PersonaFact,
        f: &PersonaFact,
    ) -> RamariaResult<i64> {
        repo::facts::save_with_version(&self.pool, old, f).await
    }
    async fn list_fact_versions(&self, seed_id: i64) -> RamariaResult<Vec<PersonaFact>> {
        repo::facts::list_versions(&self.pool, seed_id).await
    }

    // =========================================================
    // Style Stats（persona_style_stats，表达层 A3）
    // =========================================================
    async fn upsert_style_stats(&self, stats: &PersonaStyleStats) -> RamariaResult<()> {
        repo::style_stats::upsert(&self.pool, stats).await
    }
    async fn get_style_stats(&self, persona_uid: &str) -> RamariaResult<Option<PersonaStyleStats>> {
        repo::style_stats::get(&self.pool, persona_uid).await
    }

    // =========================================================
    // Personality Traits（L3 性格层）+ Trait Evidence（证据链）
    // =========================================================
    async fn save_trait(&self, t: &PersonalityTrait) -> RamariaResult<i64> {
        repo::traits::save_trait(&self.pool, t).await
    }
    async fn list_traits_by_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<PersonalityTrait>> {
        repo::traits::list_traits_by_persona(&self.pool, persona_uid).await
    }
    async fn list_traits_by_persona_all_statuses(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<PersonalityTrait>> {
        repo::traits::list_traits_all_statuses_by_persona(&self.pool, persona_uid).await
    }
    async fn get_trait(&self, id: i64) -> RamariaResult<Option<PersonalityTrait>> {
        repo::traits::get_by_id(&self.pool, id).await
    }
    async fn update_trait_confidence(
        &self,
        id: i64,
        confidence: f64,
        evidence: f64,
        consistency: f64,
    ) -> RamariaResult<()> {
        repo::traits::update_confidence(&self.pool, id, confidence, evidence, consistency).await
    }
    async fn update_trait_status(&self, id: i64, status: TraitStatus) -> RamariaResult<()> {
        repo::traits::update_status(&self.pool, id, status).await
    }
    async fn update_trait_source(&self, id: i64, source: TraitSource) -> RamariaResult<()> {
        repo::traits::update_source(&self.pool, id, source).await
    }
    async fn append_trait_history(&self, entry: &PersonalityTraitHistory) -> RamariaResult<i64> {
        repo::traits::append_history(&self.pool, entry).await
    }
    /// 覆写为按人格读取历史表（时间倒序、id 倒序）。
    async fn list_trait_history_by_persona(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<PersonalityTraitHistory>> {
        repo::traits::list_history_by_persona(&self.pool, persona_uid).await
    }

    async fn save_evidence(&self, e: &TraitEvidence) -> RamariaResult<i64> {
        repo::traits::save_evidence(&self.pool, e).await
    }
    async fn list_evidence_by_trait(&self, trait_id: i64) -> RamariaResult<Vec<TraitEvidence>> {
        repo::traits::list_evidence_by_trait(&self.pool, trait_id).await
    }
    /// 覆写为证据与特质的 JOIN 查询（事件 → 画像反查）。
    async fn list_evidence_by_event(
        &self,
        event_id: i64,
    ) -> RamariaResult<Vec<(TraitEvidence, PersonalityTrait)>> {
        repo::traits::list_evidence_by_event(&self.pool, event_id).await
    }
    /// 覆写为三表 UNION 的关键词搜索（L1 / L2 / 事实）。
    async fn keyword_search_memories(
        &self,
        query: &str,
        persona: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> RamariaResult<(Vec<KeywordSearchHit>, usize)> {
        repo::search::keyword_search(&self.pool, query, persona, limit, offset).await
    }
    /// 覆写为知识事实单表关键词查询（语义搜索的事实尾部补充）。
    async fn keyword_search_facts(
        &self,
        query: &str,
        persona: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> RamariaResult<Vec<KeywordSearchHit>> {
        repo::search::keyword_fact_hits(&self.pool, query, persona, limit, offset).await
    }
    /// 覆写为知识事实单表命中计数（语义搜索的总数口径）。
    async fn count_keyword_facts(
        &self,
        query: &str,
        persona: Option<&str>,
    ) -> RamariaResult<usize> {
        repo::search::count_keyword_facts(&self.pool, query, persona).await
    }

    // =========================================================
    // Persona Examples（Few-shot 示例）
    // =========================================================
    async fn save_example(&self, e: &PersonaExample) -> RamariaResult<i64> {
        repo::examples::save(&self.pool, e).await
    }
    async fn list_selected_examples(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<PersonaExample>> {
        repo::examples::list_selected(&self.pool, persona_uid).await
    }
    async fn list_all_examples(&self, persona_uid: &str) -> RamariaResult<Vec<PersonaExample>> {
        repo::examples::list_all(&self.pool, persona_uid).await
    }
    async fn find_example_by_pair(
        &self,
        persona_uid: &str,
        partner: &str,
        reply: &str,
    ) -> RamariaResult<Option<PersonaExample>> {
        repo::examples::find_by_pair(&self.pool, persona_uid, partner, reply).await
    }

    // =========================================================
    // Utt Blocks（原文话语块，v1.4）
    // =========================================================
    async fn get_utt_block(&self, id: i64) -> RamariaResult<Option<UttBlock>> {
        repo::utt_blocks::get_by_id(&self.pool, id).await
    }
    async fn insert_utt_block(&self, block: &UttBlock) -> RamariaResult<i64> {
        repo::utt_blocks::insert(&self.pool, block).await
    }
    async fn list_utt_blocks_by_persona(&self, persona_uid: &str) -> RamariaResult<Vec<UttBlock>> {
        repo::utt_blocks::list_by_persona(&self.pool, persona_uid).await
    }
    async fn get_latest_utt_block_by_session(
        &self,
        session_id: Uuid,
    ) -> RamariaResult<Option<UttBlock>> {
        repo::utt_blocks::get_latest_block_by_session(&self.pool, session_id).await
    }
    async fn delete_utt_block(&self, id: i64) -> RamariaResult<()> {
        repo::utt_blocks::delete_by_id(&self.pool, id).await
    }
    async fn delete_utt_blocks_by_session(&self, session_id: Uuid) -> RamariaResult<usize> {
        repo::utt_blocks::delete_by_session(&self.pool, session_id).await
    }

    // =========================================================
    // Cluster Snapshots（聚类快照）
    // =========================================================
    async fn save_cluster_snapshot(&self, s: &ClusterSnapshot) -> RamariaResult<i64> {
        repo::cluster::save(&self.pool, s).await
    }
    async fn get_current_snapshots(
        &self,
        persona_uid: &str,
        category: &str,
    ) -> RamariaResult<Vec<ClusterSnapshot>> {
        repo::cluster::get_current(&self.pool, persona_uid, category).await
    }
    async fn get_all_snapshots_with_embeddings(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<Vec<ClusterSnapshot>> {
        repo::cluster::get_all_with_embeddings(&self.pool, persona_uid).await
    }

    // =========================================================
    // Keyword Pool（关键词词典）
    // =========================================================
    async fn upsert_keyword(&self, keyword: &str) -> RamariaResult<()> {
        // keyword_pool 只接受标准化后的合法词条；非法 token 显式报错，
        // 避免"仅 warn 后 Ok(())"让调用方误以为写入成功（静默丢词）。
        let token = ramaria_core::keyword::KeywordToken::new(keyword)
            .ok_or_else(|| RamariaError::validation("关键词非法（空/超长），拒绝写入词条池"))?;
        repo::keyword::upsert(&self.pool, &token).await
    }
    /// 覆写为主键冲突 DO NOTHING 的幂等注入（已存在保持现状，不改任何列）。
    async fn seed_keyword_canonical(&self, keyword: &str) -> RamariaResult<bool> {
        // 与 upsert_keyword 同一防御口径：非法词条显式拒绝，不静默丢词。
        let token = ramaria_core::keyword::KeywordToken::new(keyword)
            .ok_or_else(|| RamariaError::validation("关键词非法（空/超长），拒绝写入词条池"))?;
        repo::keyword::seed_canonical(&self.pool, &token).await
    }
    async fn list_keywords(&self) -> RamariaResult<Vec<String>> {
        let tokens = repo::keyword::list_all(&self.pool).await?;
        Ok(tokens.into_iter().map(|t| t.into_inner()).collect())
    }
    async fn list_canonical_keywords(&self) -> RamariaResult<Vec<String>> {
        let rows = repo::keyword::list_canonicals(&self.pool).await?;
        Ok(rows.into_iter().map(|r| r.keyword).collect())
    }
    async fn list_established_keywords(&self) -> RamariaResult<Vec<String>> {
        let rows = repo::keyword::list_established(&self.pool).await?;
        Ok(rows.into_iter().map(|r| r.keyword).collect())
    }
    async fn list_keyword_pool_entries(&self) -> RamariaResult<Vec<KeywordPoolRow>> {
        repo::keyword::list_pool_rows(&self.pool).await
    }
    /// 覆写为按文本的批量状态查询（空输入不访问数据库）。
    async fn list_keyword_statuses(
        &self,
        keywords: &[String],
    ) -> RamariaResult<Vec<(String, Option<String>)>> {
        repo::keyword::list_keyword_statuses(&self.pool, keywords).await
    }
    /// 覆写为 join 规范词文本的待确认别名查询。
    async fn list_pending_aliases(&self) -> RamariaResult<Vec<PendingAliasRow>> {
        repo::keyword::list_pending_aliases(&self.pool).await
    }
    /// 覆写为条件 UPDATE（仅命中 pending 行，未命中返回 false）。
    async fn confirm_keyword_alias(&self, alias_id: i64) -> RamariaResult<bool> {
        repo::keyword::confirm_alias(&self.pool, alias_id).await
    }
    /// 覆写为条件 UPDATE（仅命中 pending 行，未命中返回 false）。
    async fn reject_keyword_alias(&self, alias_id: i64) -> RamariaResult<bool> {
        repo::keyword::reject_alias(&self.pool, alias_id).await
    }
    /// 覆写为主键冲突 DO NOTHING 的幂等登记（已存在行保持现状，不改状态与计数）。
    async fn upsert_pending_alias(
        &self,
        alias: &str,
        canonical_id: i64,
        use_count: u32,
    ) -> RamariaResult<bool> {
        // 与 upsert_keyword 同一防御口径：非法词条显式拒绝，不静默丢词。
        let token = ramaria_core::keyword::KeywordToken::new(alias)
            .ok_or_else(|| RamariaError::validation("关键词非法（空/超长），拒绝写入词条池"))?;
        repo::keyword::upsert_pending(&self.pool, &token, canonical_id, use_count).await
    }
    // =========================================================
    // Sticker Assets（表情资产）
    // =========================================================
    async fn insert_sticker_asset(&self, asset: &StickerAsset) -> RamariaResult<i64> {
        repo::sticker_assets::insert(&self.pool, asset).await
    }
    async fn list_sticker_assets(&self) -> RamariaResult<Vec<StickerAsset>> {
        repo::sticker_assets::list_all(&self.pool).await
    }
    async fn get_sticker_asset(&self, id: i64) -> RamariaResult<Option<StickerAsset>> {
        repo::sticker_assets::get(&self.pool, id).await
    }
    async fn update_sticker_asset(
        &self,
        id: i64,
        description: Option<&str>,
        tags: Option<&[String]>,
    ) -> RamariaResult<bool> {
        repo::sticker_assets::update(&self.pool, id, description, tags).await
    }
    async fn delete_sticker_asset(&self, id: i64) -> RamariaResult<bool> {
        repo::sticker_assets::delete(&self.pool, id).await
    }
}
