//! crates/ramaria-service/src/chat/tests_personality.rs - Ramaria 产品路径 L3 画像注入用例
//!
//! 设计特点:
//! - 由 chat 模块以 `#[cfg(test)] mod tests_personality;` 收纳
//! - 覆盖 `[personality].inject_enabled` 的产品路径行为：默认关闭、显式开启注入
//! - 使用真实 SQLite 临时库 + mock LLM：断言以记录到的 LLM 请求为准
//!
//! 安全约束:
//! - 仅使用合成样例数据与临时目录，不涉及真实 API key / 网络调用 / 用户数据。

use super::tests::REPLY;
use crate::test_support::{MockLlm, engine_with_shared_llm, seed_persona};
use crate::types::{CHANNEL_MCP, ChatSendRequest, DEFAULT_PERSONA_UID};
use ramaria_core::config::RamariaConfig;
use ramaria_core::traits::StoreCrud;
use ramaria_core::types::{PersonalityTrait, TraitLayer, TraitSource};
use ramaria_storage::SqliteStorage;
use std::sync::Arc;

/// 构造生成请求（默认人格、通道 mcp）。
fn request(message: &str, conversation_id: &str) -> ChatSendRequest {
    ChatSendRequest {
        message: message.to_string(),
        persona: Some(DEFAULT_PERSONA_UID.to_string()),
        session_id: None,
        conversation_id: Some(conversation_id.to_string()),
        channel: CHANNEL_MCP.to_string(),
    }
}

/// 写入一条 active 性格标签（产品路径注入断言用）。
async fn seed_active_trait(storage: &SqliteStorage, persona: &str) {
    storage
        .save_trait(&PersonalityTrait::new(
            persona.to_string(),
            TraitLayer::Primary,
            "慢热".to_string(),
            "只在被问起时才说的心事".to_string(),
            TraitSource::Manual,
            1,
        ))
        .await
        .expect("写入性格标签应成功");
}

/// 产品路径默认：L3 画像注入关闭，系统提示不含性格标签文本。
#[tokio::test]
async fn product_prompt_hides_traits_by_default() {
    let llm = Arc::new(MockLlm::with_reply(REPLY));
    let (engine, storage, dir) = engine_with_shared_llm(
        "chat-traits-default-off",
        Arc::clone(&llm),
        RamariaConfig::default(),
        None,
    )
    .await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    seed_active_trait(&storage, DEFAULT_PERSONA_UID).await;

    engine
        .chat_send(request("你好", "client-traits-off"))
        .await
        .expect("生成应成功");

    let prompt = llm.last_request().expect("应记录 LLM 请求").system_prompt;
    assert!(
        !prompt.contains("只在被问起时才说的心事"),
        "默认关闭时不应注入性格标签: {prompt}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 产品路径显式开启：性格标签进入系统提示（保留手动开启能力）。
#[tokio::test]
async fn product_prompt_injects_traits_when_enabled() {
    let llm = Arc::new(MockLlm::with_reply(REPLY));
    let mut config = RamariaConfig::default();
    config.personality.inject_enabled = true;
    let (engine, storage, dir) =
        engine_with_shared_llm("chat-traits-enabled", Arc::clone(&llm), config, None).await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    seed_active_trait(&storage, DEFAULT_PERSONA_UID).await;

    engine
        .chat_send(request("你好", "client-traits-on"))
        .await
        .expect("生成应成功");

    let prompt = llm.last_request().expect("应记录 LLM 请求").system_prompt;
    assert!(
        prompt.contains("只在被问起时才说的心事"),
        "显式开启后应注入性格标签: {prompt}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
