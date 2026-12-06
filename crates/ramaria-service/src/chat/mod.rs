//! crates/ramaria-service/src/chat/mod.rs - Ramaria 生成用例（非流式 chat_send 与流式 chat_stream 的统一实现）
//!
//! 设计特点:
//! - 单一实现：非流式（通道入口）与流式（交互入口）共用同一份前置编排——参数与策略校验 /
//!   状态与隐私门禁 / 会话定位 / 历史窗口 / 记忆召回 / Prompt 装配 / Token 预算；
//!   宿主差异（门禁、桥接、弱反馈、流式转发）由模式参数表达
//! - 与在线管线同源：记忆召回走共用 `assemble_recall`，Prompt 走 `ramaria_memory::chat`
//!   的共用素材加载与渲染（示例预选 / 脉络素材同源）
//! - 历史窗口配置驱动：分页 20 条倒序加载，加载条数与字符预算取 `[session]` 配置
//! - 失败不留半条：非流式仅在 LLM 成功后落库；流式先落用户消息，
//!   助手回复仅在无错且非空时落库（用户消息落库失败经事件流传出错误）
//! - 降级纪律：行为路由 / 知识事实 / 示例 / 脉络任一环节失败或关闭均静默降级，不阻塞生成
//! - 主动生成：assistant-only 的主动开口用例随同模块收纳，复用同一份前置编排
//! - 隐私：日志只记会话 id、人格与长度，不记消息与回复内容
//!
//! 模块划分:
//! - `steps`：请求形态与前置编排（校验 / 门禁 / 会话定位 / 弱反馈）；
//! - `history`：历史窗口加载（配置驱动分页 + 附件渲染 + 发言人前缀）；
//! - `social`：社交会话判定辅助（群聊判定 / 发言人前缀 / 只读拒绝文案）；
//! - `render`：历史窗口附件行加载与渲染映射（字符预算统计与注入共用）；
//! - `context`：记忆召回与素材装载 + 系统 Prompt 装配与 Token 预算；
//! - `generate`：用例入口（非流式 / 流式）与生成侧（LLM 调用 / 落库 / 事件桥接）；
//! - `proactive`：主动生成用例（assistant-only，门禁静默跳过）。

mod context;
mod generate;
mod history;
mod proactive;
mod render;
mod social;
mod steps;

// 用例入口 re-export：`crate::chat::run` / `crate::chat::stream` 为入口层既有调用路径
pub(crate) use generate::{answer_eval, reply_to_inbound, run, stream};
// 主动生成入口 re-export：供引擎用例门面调用（主动调度接入前无生产调用方）
pub(crate) use proactive::run as run_proactive;
// 素材装载与提示装配步骤 re-export：供人格提示词预览用例复用（同一份装配链路）
pub(crate) use context::{
    step_build_prompt, step_load_examples, step_load_knowledge, step_load_narrative, step_recall,
    step_route_behavior,
};

// =========================================================
// 单元测试
// =========================================================

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_social;

#[cfg(test)]
mod tests_stream;

#[cfg(test)]
mod tests_eval;

#[cfg(test)]
mod tests_thinking;

#[cfg(test)]
mod tests_recall;

#[cfg(test)]
mod tests_personality;
