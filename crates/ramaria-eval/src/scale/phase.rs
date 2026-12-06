//! crates/ramaria-eval/src/scale/phase.rs - 规模测量的冷跑与热跑
//!
//! 设计特点:
//! - 冷跑每轮新建引擎，装配与首次召回分开计时
//! - 构建期用 25ms 采样线程记录 RSS 峰值，构建结束即停止并回收线程
//! - 热召回按查询轮换，语料戳计时只走 `ensure_index_loaded` 已加载路径
//! - 毫秒分位数由 `stats` 模块计算，语料戳另记微秒均值以支撑亚毫秒证据

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use ramaria_core::error::{RamariaError, RamariaResult};
use ramaria_service::{Engine, EngineOptions, RecallRequest};

use super::stats;
use super::{RSS_SAMPLE_INTERVAL, ScaleMeasure};
use crate::measure::{current_rss_bytes, elapsed_ms};

/// 冷跑：每轮新建引擎，测装配与首次召回；返回最后一轮引擎与两列原始耗时。
pub(super) async fn cold_phase(
    db: &Path,
    config: &Path,
    persona: &str,
    queries: &[String],
    cold_runs: u32,
) -> RamariaResult<(Engine, Vec<u64>, Vec<u64>)> {
    let mut open_ms = Vec::with_capacity(cold_runs as usize);
    let mut first_recall_ms = Vec::with_capacity(cold_runs as usize);
    let mut kept: Option<Engine> = None;

    for index in 0..cold_runs {
        let started = Instant::now();
        let engine = Engine::open_with(EngineOptions::new(db).with_config_path(config)).await?;
        open_ms.push(elapsed_ms(started));

        let query = queries[index as usize % queries.len()].clone();
        let started = Instant::now();
        engine
            .recall(RecallRequest {
                persona: Some(persona.to_string()),
                query: Some(query),
                ..Default::default()
            })
            .await?;
        first_recall_ms.push(elapsed_ms(started));

        // 替换上一轮引擎即触发 drop，保证每轮都是新进程内的空索引起点。
        kept = Some(engine);
    }

    let engine = kept.ok_or_else(|| RamariaError::validation("--cold-runs 至少为 1"))?;
    Ok((engine, open_ms, first_recall_ms))
}

/// 构建与热跑：重建索引计时 + 峰值 RSS + 热召回 + 语料戳计时。
pub(super) async fn measure_phase(
    engine: &Engine,
    persona: &str,
    queries: &[String],
    warm_runs: u32,
    open_ms: Vec<u64>,
    cold_first_recall_ms: Vec<u64>,
) -> RamariaResult<ScaleMeasure> {
    let rss_before_build = current_rss_bytes();
    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(AtomicU64::new(0));
    let samples = Arc::new(AtomicUsize::new(0));
    let sampler = spawn_rss_sampler(stop.clone(), peak.clone(), samples.clone());

    let started = Instant::now();
    let build_result = engine.rebuild_index().await;
    let index_build_ms = elapsed_ms(started);
    stop.store(true, Ordering::SeqCst);
    let _ = sampler.join();
    build_result?;

    let rss_peak_build = (samples.load(Ordering::SeqCst) > 0).then(|| peak.load(Ordering::SeqCst));
    let rss_after_build = current_rss_bytes();

    let first_query = queries[0].clone();
    let started = Instant::now();
    engine
        .recall(RecallRequest {
            persona: Some(persona.to_string()),
            query: Some(first_query),
            ..Default::default()
        })
        .await?;
    let post_build_first_recall_ms = elapsed_ms(started);

    let mut warm = Vec::with_capacity(warm_runs as usize);
    for index in 0..warm_runs {
        let query = queries[index as usize % queries.len()].clone();
        let started = Instant::now();
        engine
            .recall(RecallRequest {
                persona: Some(persona.to_string()),
                query: Some(query),
                ..Default::default()
            })
            .await?;
        warm.push(elapsed_ms(started));
    }

    let mut stamps = Vec::with_capacity(warm_runs as usize);
    let mut stamp_us_total: u128 = 0;
    for _ in 0..warm_runs {
        let started = Instant::now();
        engine.ensure_index_loaded().await?;
        let elapsed = started.elapsed();
        stamp_us_total += elapsed.as_micros();
        stamps.push(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
    }
    // 单次平均微秒：整除截断，不四舍五入。
    let stamp_avg_us = u64::try_from(stamp_us_total / u128::from(warm_runs)).unwrap_or(u64::MAX);

    Ok(ScaleMeasure {
        open_ms,
        cold_first_recall_ms,
        rss_before_build,
        rss_peak_build,
        rss_after_build,
        index_build_ms,
        post_build_first_recall_ms,
        warm_recall_p50_ms: stats::percentile(&warm, 0.50).unwrap_or(0),
        warm_recall_p95_ms: stats::percentile(&warm, 0.95).unwrap_or(0),
        stamp_p50_ms: stats::percentile(&stamps, 0.50).unwrap_or(0),
        stamp_p95_ms: stats::percentile(&stamps, 0.95).unwrap_or(0),
        stamp_avg_us,
    })
}

/// 启动 25ms 采样线程，记录构建期 RSS 峰值。
fn spawn_rss_sampler(
    stop: Arc<AtomicBool>,
    peak: Arc<AtomicU64>,
    samples: Arc<AtomicUsize>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            if let Some(value) = current_rss_bytes() {
                peak.fetch_max(value, Ordering::SeqCst);
                samples.fetch_add(1, Ordering::SeqCst);
            }
            std::thread::sleep(RSS_SAMPLE_INTERVAL);
        }
    })
}

/// 字节数的人类可读形式（未取证显示原文）。
pub(super) fn display_bytes(value: Option<u64>) -> String {
    match value {
        Some(bytes) => format!("{bytes}B"),
        None => "未取证".to_string(),
    }
}
