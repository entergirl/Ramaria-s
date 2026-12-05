//! crates/ramaria-service/src/engine/usecases_browse.rs - Ramaria 浏览域用例挂载
//!
//! 设计特点:
//! - 以只读用例为主（会话未读标记为唯一写操作）：实现体在 `browse` 模块，本层只做入口挂载
//! - 记忆浏览：L1（会话口径 / persona 未吸收口径）、L2 事件、L3 标签与三层画像
//! - 知识浏览：活跃事实分页、单条事实版本链、按字段分组与版本链折叠
//! - 会话浏览：列表聚合与分页、消息正序 / 分页翻正、详情与计数、未读标记与汇总
//! - 会话图片：按消息与序号读取图片字节（缓存优先）、客户端缓存清理
//! - 证据链：trait → 证据记录 → 事件 → L1 溯源 → 证据片段
//! - 空态语义：不存在 / 无数据返回空列表或空链（非错误），由用例实现保证

use std::path::Path;

use ramaria_core::error::RamariaResult;
use uuid::Uuid;

use crate::attachment_cache::AttachmentCacheStat;
use crate::attachment_read::AttachmentImage;
use crate::types::{
    ChannelOverviewView, FactBrowsePage, FactBrowseRequest, FactDetailView, GroupedFactsView,
    L1BrowsePage, L1BrowseRequest, L1MemoryView, L2BrowsePage, L2BrowseRequest, L3TraitView,
    MemorySearchPage, MemorySearchRequest, PersonalityProfileView, ProfileStatusView,
    SessionBrowsePage, SessionBrowseRequest, SessionDetailView, SessionMessagesRequest,
    SessionMessagesView, TraitEvidenceRequest, TraitEvidenceView, TraitHistoryPage,
    TraitHistoryRequest, TraitReverseView,
};

use super::Engine;

// =========================================================
// 记忆与会话浏览用例
// =========================================================

impl Engine {
    /// L1 记忆浏览用例：按会话收集摘要（桌面口径）或按 persona 取未吸收摘要（CLI 口径）。
    ///
    /// 返回:
    /// - `items`（分页后的摘要视图）与 `total`（排序后、分页前的条数）。
    pub async fn memory_l1(&self, req: L1BrowseRequest) -> RamariaResult<L1BrowsePage> {
        crate::browse::l1(self, req).await
    }

    /// L1 摘要按会话读取用例（封存结果的核对口径）。
    ///
    /// 返回:
    /// - 目标会话的全部摘要视图；会话不存在或无摘要均返回空列表（不报错）。
    pub async fn memory_l1_by_session(&self, session_id: Uuid) -> RamariaResult<Vec<L1MemoryView>> {
        crate::browse::l1_by_session(self, session_id).await
    }

    /// L2 事件浏览用例：persona 过滤分页（分页前总数）或全人格合并后统一排序截断。
    ///
    /// 返回:
    /// - `items` 与 `total`（分页前的条数）。
    pub async fn memory_l2(&self, req: L2BrowseRequest) -> RamariaResult<L2BrowsePage> {
        crate::browse::l2(self, req).await
    }

    /// L3 性格标签浏览用例（扁平列表；persona 缺省时合并全部人格）。
    pub async fn memory_l3(&self, persona: Option<&str>) -> RamariaResult<Vec<L3TraitView>> {
        crate::browse::l3(self, persona).await
    }

    /// L3 三层性格画像用例（base / primary / accent 分组，仅生效标签；人格不存在报错）。
    pub async fn personality_profile(
        &self,
        persona_uid: &str,
    ) -> RamariaResult<PersonalityProfileView> {
        crate::browse::personality_profile(self, persona_uid).await
    }

    /// 画像数据状态用例（有效样本量与可信度区间：insufficient / preliminary / trusted）。
    pub async fn profile_status(&self, persona_uid: &str) -> RamariaResult<ProfileStatusView> {
        crate::browse::profile_status(self, persona_uid).await
    }

    /// 性格标签证据链用例：trait → 证据记录 → 事件 → L1 溯源 → 证据片段。
    ///
    /// 返回:
    /// - 单元素列表（证据链视图）；无证据记录时返回单条空链（非错误）。
    pub async fn memory_trait_evidence(
        &self,
        req: TraitEvidenceRequest,
    ) -> RamariaResult<Vec<TraitEvidenceView>> {
        crate::browse::trait_evidence(self, req).await
    }

    /// 事件 → 画像反查用例。
    ///
    /// 返回:
    /// - 该事件关联的生效特质（按 `score * decay` 降序）；无证据返回空列表。
    pub async fn trait_reverse(&self, event_id: i64) -> RamariaResult<Vec<TraitReverseView>> {
        crate::browse::trait_reverse(self, event_id).await
    }

    /// 画像更新历史用例（时间倒序，可选按特质过滤）。
    ///
    /// 返回:
    /// - `items`（截断后的历史）与 `total`（过滤后、截断前的条数）。
    pub async fn trait_history(&self, req: TraitHistoryRequest) -> RamariaResult<TraitHistoryPage> {
        crate::browse::trait_history(self, req).await
    }

    /// 全库记忆搜索用例（关键词 / 语义，L1 / L2 / 知识事实统一分页）。
    ///
    /// 返回:
    /// - 命中页；语义不可用时实际模式回退关键词并在 `degraded` 标记原因。
    pub async fn search_memories(
        &self,
        req: MemorySearchRequest,
    ) -> RamariaResult<MemorySearchPage> {
        crate::browse::search_memories(self, req).await
    }

    /// 记忆单元证据导出用例：单元 → 覆盖的消息 id 集合（评测侧核对召回证据覆盖）。
    ///
    /// 参数:
    /// - `layer`: 单元层级（`l1` / `l2` / `l3` / `utt`）。
    /// - `id`: 单元主键；`l1` 为 UUID 字符串，其余为十进制整数。
    ///
    /// 返回:
    /// - 该单元覆盖的消息 id 列表（按来源顺序去重）；单元不存在或无可用区间返回空列表。
    ///
    /// 说明:
    /// - L1 直读摘要区间，L2 经 `event_sources`，L3 经 `ref_*` 与 `trait_evidence`，
    ///   utt 直读块区间；层名或 id 形态不符返回业务校验错误。
    pub async fn memory_unit_sources(&self, layer: &str, id: &str) -> RamariaResult<Vec<String>> {
        crate::browse::memory_unit_sources(self, layer, id).await
    }

    /// 知识事实浏览用例：活跃事实，可选按字段过滤后分页。
    ///
    /// 返回:
    /// - `items`（全字段视图）与 `total`（分页前的条数）。
    pub async fn memory_facts(&self, req: FactBrowseRequest) -> RamariaResult<FactBrowsePage> {
        crate::browse::facts(self, req).await
    }

    /// 单条事实详情用例：含完整版本链（链头最早在前）；不存在时返回 `None`。
    pub async fn memory_fact_detail(&self, id: i64) -> RamariaResult<Option<FactDetailView>> {
        crate::browse::fact_detail(self, id).await
    }

    /// 知识事实分组用例：按字段分组 + 多版本事实的版本链折叠数据。
    pub async fn memory_facts_grouped(&self, persona: &str) -> RamariaResult<GroupedFactsView> {
        crate::browse::facts_grouped(self, persona).await
    }

    /// 会话列表浏览用例：开始时间倒序 + 消息计数聚合 + 分页（`limit` 缺省返回全部）。
    pub async fn session_list(
        &self,
        req: SessionBrowseRequest,
    ) -> RamariaResult<SessionBrowsePage> {
        crate::browse::sessions(self, req).await
    }

    /// 会话消息浏览用例：全量正序（`limit` 为 None）或最新在前分页后翻正。
    pub async fn session_messages(
        &self,
        req: SessionMessagesRequest,
    ) -> RamariaResult<SessionMessagesView> {
        crate::browse::session_messages(self, req).await
    }

    /// 会话消息游标分页用例（加载更早的一页）。
    ///
    /// 参数:
    /// - `before_ms`: 游标时间（Unix 毫秒；须为正）；
    /// - `before_id`: 游标消息 id（同毫秒内的次序键，可空）；
    /// - `limit`: 本页条数（钳制到 1..=1000）。
    pub async fn session_messages_before(
        &self,
        session_id: Uuid,
        before_ms: i64,
        before_id: Option<String>,
        limit: i64,
    ) -> RamariaResult<SessionMessagesView> {
        crate::browse::session_messages_before(self, session_id, before_ms, before_id, limit).await
    }

    /// 会话详情用例：会话元数据 + 消息页（全量或分页后翻正）。
    ///
    /// 返回:
    /// - 会话不存在时返回 `Validation` 错误。
    pub async fn session_detail(
        &self,
        session_id: Uuid,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> RamariaResult<SessionDetailView> {
        crate::browse::session_detail(self, session_id, limit, offset).await
    }

    /// 会话消息计数用例（诊断用；查询失败按 0 处理，不阻塞主流程）。
    pub async fn count_session_messages(&self, session_id: Uuid) -> usize {
        crate::browse::count_session_messages(self, session_id).await
    }

    /// 标记会话已读用例：推进已读时间到当前（幂等；会话不存在也视为成功）。
    pub async fn session_mark_read(&self, session_id: Uuid) -> RamariaResult<()> {
        crate::browse::mark_session_read(self, session_id).await
    }

    /// 全部会话未读总数用例（托盘徽标与全局未读提示口径）。
    pub async fn unread_total(&self) -> RamariaResult<u32> {
        crate::browse::unread_total(self).await
    }

    /// 通道会话概览用例：该通道的活跃会话数与最近活动时间（只读聚合）。
    pub async fn channel_overview(&self, channel: &str) -> RamariaResult<ChannelOverviewView> {
        crate::browse::channel_overview(self, channel).await
    }
}

// =========================================================
// 会话图片读取用例
// =========================================================

impl Engine {
    /// 读取消息中第 `slot` 个图片槽位的图片字节（缓存优先 → 导出根定位）。
    ///
    /// 说明:
    /// - 供会话浏览展示真图；`slot` 为正文中图片的出现下标（从 0 起）；
    /// - 消息不存在 / 序号越界 / 无本地文件均为业务校验错误。
    ///
    /// 参数:
    /// - `message_id`: 目标消息 id。
    /// - `slot`: 图片槽位下标。
    /// - `cache_dir`: 客户端图片缓存目录。
    pub async fn read_message_attachment_image(
        &self,
        message_id: Uuid,
        slot: usize,
        cache_dir: &Path,
    ) -> RamariaResult<AttachmentImage> {
        crate::attachment_read::read_message_image(self, message_id, slot, cache_dir).await
    }

    /// 清理客户端图片缓存（仅第一层文件，不递归子目录）。
    ///
    /// 返回:
    /// - 成功删除的文件数与字节数（目录不存在时全 0）。
    pub async fn clear_attachment_cache(
        &self,
        cache_dir: &Path,
    ) -> RamariaResult<AttachmentCacheStat> {
        crate::attachment_cache::clear(cache_dir)
    }
}
