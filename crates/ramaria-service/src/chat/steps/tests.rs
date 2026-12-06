//! crates/ramaria-service/src/chat/steps/tests.rs - Ramaria 生成前置步骤单元测试
//!
//! 设计特点:
//! - 由 `chat::steps` 以 `#[cfg(test)] mod tests;` 收纳，经 `use super::*` 取用私有项
//! - 覆盖画像层标签计数的取值口径：评测掩码优先，产品路径跟随配置开关
//! - 使用真实 SQLite 临时库与合成样例，不访问网络与真实用户数据

use super::*;
use crate::test_support::{engine_with_db, seed_persona};
use ramaria_core::types::{PersonalityTrait, TraitLayer, TraitSource};

/// 写入一条 active 性格标签。
async fn seed_active_trait(storage: &dyn StorageBackend) {
    storage
        .save_trait(&PersonalityTrait::new(
            DEFAULT_PERSONA_UID.to_string(),
            TraitLayer::Primary,
            "慢热".to_string(),
            "只在被问起时才说的心事".to_string(),
            TraitSource::Manual,
            1,
        ))
        .await
        .expect("写入性格标签应成功");
}

/// 计数口径：产品跟随 `[personality].inject_enabled`，评测以层掩码为准。
#[tokio::test]
async fn count_active_traits_follows_product_switch_and_eval_mask() {
    let (_engine, storage, dir) = engine_with_db("steps-trait-count").await;
    seed_persona(&storage, DEFAULT_PERSONA_UID).await;
    seed_active_trait(storage.as_ref()).await;

    let config = RamariaConfig::default();
    assert_eq!(
        count_active_traits(storage.as_ref(), &config, DEFAULT_PERSONA_UID, None).await,
        0,
        "产品默认关闭时不统计标签"
    );

    let mut enabled = config.clone();
    enabled.personality.inject_enabled = true;
    assert_eq!(
        count_active_traits(storage.as_ref(), &enabled, DEFAULT_PERSONA_UID, None).await,
        1,
        "产品显式开启后按 active 标签计数"
    );

    let eval_off = EvalChatOptions {
        mask: crate::types::EvalInjectionMask {
            l3: false,
            ..crate::types::EvalInjectionMask::memory_only()
        },
        ..EvalChatOptions::default()
    };
    assert_eq!(
        count_active_traits(
            storage.as_ref(),
            &enabled,
            DEFAULT_PERSONA_UID,
            Some(&eval_off)
        )
        .await,
        0,
        "评测掩码关闭时即使产品开启也不统计"
    );

    let eval_on = EvalChatOptions {
        mask: crate::types::EvalInjectionMask {
            l3: true,
            ..crate::types::EvalInjectionMask::memory_only()
        },
        ..EvalChatOptions::default()
    };
    assert_eq!(
        count_active_traits(
            storage.as_ref(),
            &config,
            DEFAULT_PERSONA_UID,
            Some(&eval_on)
        )
        .await,
        1,
        "评测开启不受产品默认关闭影响"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
