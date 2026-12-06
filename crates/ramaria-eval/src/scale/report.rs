//! crates/ramaria-eval/src/scale/report.rs - 规模测量产物渲染
//!
//! 设计特点:
//! - JSON 按结构体字段直出，缺失值保持 `null`
//! - Markdown 只写条件与结果，空值统一写“未取证”，不使用 N/A
//! - 表格顺序固定，便于两次测量逐行对照
//! - 渲染纯函数，不做格式化以外的计算

use std::fmt::Write as _;

use super::ScaleReport;

impl ScaleReport {
    /// 序列化为 JSON 文本（带换行）。
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).unwrap_or_else(|_| String::from("{}"));
        text.push('\n');
        text
    }

    /// 序列化为 Markdown 文本（条件表 + 数据库表 + 测量表）。
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        let conditions = &self.conditions;
        let target = &self.target;
        let measure = &target.measure;

        let _ = writeln!(out, "# {} 规模测量", target.label);
        out.push('\n');

        out.push_str("## 条件\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(&mut out, "app_version", &conditions.app_version);
        row(&mut out, "os", &conditions.os);
        row(&mut out, "arch", &conditions.arch);
        row(&mut out, "cpu_cores", &opt(conditions.cpu_cores));
        row(
            &mut out,
            "total_memory_bytes",
            &opt(conditions.total_memory_bytes),
        );
        row(&mut out, "cold_definition", &conditions.cold_definition);
        row(&mut out, "warm_definition", &conditions.warm_definition);
        row(
            &mut out,
            "config_sha256",
            &opt(conditions.config_sha256.as_deref()),
        );
        row(
            &mut out,
            "config_override",
            &conditions.config_override.to_string(),
        );
        row(
            &mut out,
            "refresh_interval_seconds",
            &conditions.refresh_interval_seconds.to_string(),
        );
        row(
            &mut out,
            "injection_budget_enabled",
            &conditions.injection_budget_enabled.to_string(),
        );
        row(
            &mut out,
            "memory_layer_budget_chars",
            &conditions.memory_layer_budget_chars.to_string(),
        );
        row(
            &mut out,
            "decay_enabled",
            &conditions.decay_enabled.to_string(),
        );
        row(
            &mut out,
            "enable_vector",
            &conditions.enable_vector.to_string(),
        );
        row(
            &mut out,
            "embedding_model_id_present",
            &conditions.embedding_model_id_present.to_string(),
        );
        row(
            &mut out,
            "embedding_model_path_present",
            &conditions.embedding_model_path_present.to_string(),
        );
        row(
            &mut out,
            "embedding_model_file",
            &opt(conditions.embedding_model_file.as_deref()),
        );
        row(
            &mut out,
            "embedding_dim_min",
            &opt(conditions.embedding_dim_min),
        );
        row(
            &mut out,
            "embedding_dim_max",
            &opt(conditions.embedding_dim_max),
        );
        row(
            &mut out,
            "source_schema_version",
            &opt(conditions.source_schema_version),
        );
        row(&mut out, "work_db_mode", &conditions.work_db_mode);
        row(
            &mut out,
            "work_db_normalized",
            &conditions.work_db_normalized.to_string(),
        );
        row(
            &mut out,
            "work_db_checksum_patched",
            &conditions.work_db_checksum_patched.to_string(),
        );
        row(&mut out, "started_at", &conditions.started_at);
        row(&mut out, "query_count", &conditions.query_count.to_string());

        out.push_str("\n## 数据库\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(&mut out, "file_bytes", &target.db.bytes.to_string());
        row(&mut out, "sha256", &target.db.sha256);
        row(&mut out, "messages", &target.db.messages.to_string());
        row(&mut out, "memory_l1", &target.db.l1.to_string());
        row(&mut out, "memory_events", &target.db.events.to_string());
        row(&mut out, "utt_blocks", &target.db.utt.to_string());
        row(&mut out, "memory_vectors", &target.db.vectors.to_string());
        row(&mut out, "personas", &target.db.personas.to_string());
        row(&mut out, "dim_min", &opt(target.vector.dim_min));
        row(&mut out, "dim_max", &opt(target.vector.dim_max));
        row(
            &mut out,
            "vector_theory_bytes",
            &target.vector.theory_bytes.to_string(),
        );

        out.push_str("\n## 测量\n\n");
        out.push_str("| 项 | 值 |\n| --- | --- |\n");
        row(&mut out, "open_ms", &series(&measure.open_ms));
        row(
            &mut out,
            "cold_first_recall_ms",
            &series(&measure.cold_first_recall_ms),
        );
        row(&mut out, "rss_before_build", &opt(measure.rss_before_build));
        row(&mut out, "rss_peak_build", &opt(measure.rss_peak_build));
        row(&mut out, "rss_after_build", &opt(measure.rss_after_build));
        row(
            &mut out,
            "index_build_ms",
            &measure.index_build_ms.to_string(),
        );
        row(
            &mut out,
            "post_build_first_recall_ms",
            &measure.post_build_first_recall_ms.to_string(),
        );
        row(
            &mut out,
            "warm_recall_p50_ms",
            &measure.warm_recall_p50_ms.to_string(),
        );
        row(
            &mut out,
            "warm_recall_p95_ms",
            &measure.warm_recall_p95_ms.to_string(),
        );
        row(&mut out, "stamp_p50_ms", &measure.stamp_p50_ms.to_string());
        row(&mut out, "stamp_p95_ms", &measure.stamp_p95_ms.to_string());
        row(&mut out, "stamp_avg_us", &measure.stamp_avg_us.to_string());

        out.push_str(
            "\n说明：vector_theory_bytes = SUM(dim * 4)，按 float32 计算，省略行与 BLOB 头开销；\
             file_bytes 与 sha256 取源库 ramaria.db 主文件（不含 -wal）；\
             checksum_patch 表示只修正副本迁移记录、库内容未重写；\
             schema_rebuild 表示按当前 migration 重建后灌入源数据；\
             stamp_avg_us 为单次平均耗时（微秒，整除截断）。\n",
        );
        out
    }
}

/// 追加一行表格。
fn row(out: &mut String, key: &str, value: &str) {
    let _ = writeln!(out, "| {key} | {value} |");
}

/// 可选值渲染：缺项写“未取证”。
fn opt<T: std::fmt::Display>(value: Option<T>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "未取证".to_string())
}

/// 耗时序列渲染：空序列写“未取证”，否则以斜杠分隔。
fn series(values: &[u64]) -> String {
    if values.is_empty() {
        return "未取证".to_string();
    }
    values
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(" / ")
}
