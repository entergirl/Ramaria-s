//! crates/ramaria-memory/src/l1/summarizer/generate/repair.rs - L1 解析失败的单次修复重试
//!
//! 设计特点:
//! - 只在 JSON 解析失败后触发一次：原 prompt 追加修复要求重发，不改成功路径的字段语义。
//! - LLM 调用失败不在此重试，交由上层任务重试与补扫按既有语义处理。
//! - 重试使用新的 request_id，沿用首次请求的 temperature 与 max_tokens。
//! - 重试前后各记一条日志，只含 session / request_id / 长度与成败，不含提示词与响应原文。
//! - 重试仍失败返回带首轮上下文的校验错误，块级降级与失败登记保持原样。

use ramaria_core::traits::ChatRequest;
use ramaria_core::{RamariaError, RamariaResult};
use tracing::{debug, warn};
use uuid::Uuid;

use super::super::L1Summarizer;
use super::super::types::L1SummaryResponse;
use crate::l1::prompt::build_l1_repair_prompt;

impl<'a> L1Summarizer<'a> {
    /// 首轮解析失败后按修复提示词重发一次，并解析重试响应。
    ///
    /// 参数:
    /// - `session_id`: 来源 session（日志用）。
    /// - `request_id`: 首轮请求 id（日志关联用）。
    /// - `original_prompt`: 首轮 user message（追加修复要求后重发）。
    /// - `first_response_len`: 首轮响应字符数（只记长度，供诊断）。
    /// - `first_error`: 首轮解析错误（重试仍失败时并入错误上下文）。
    ///
    /// 返回:
    /// - 重试响应通过解析 → 解析结果；
    /// - 重试的 LLM 调用失败 → LLM 错误（不再重试）；
    /// - 重试响应仍解析失败 → 带首轮上下文的校验错误。
    pub(super) async fn repair_parse_summary(
        &self,
        session_id: Uuid,
        request_id: Uuid,
        original_prompt: &str,
        first_response_len: usize,
        first_error: RamariaError,
    ) -> RamariaResult<L1SummaryResponse> {
        let retry_request_id = Uuid::new_v4();
        warn!(
            %session_id,
            %request_id,
            %retry_request_id,
            first_response_len,
            "L1 摘要首轮解析失败，追加修复要求重试一次"
        );

        let retry_request = ChatRequest {
            system_prompt: String::new(),
            memory_context: None,
            history: vec![],
            user_message: build_l1_repair_prompt(original_prompt),
            temperature: self.config.temperature,
            max_tokens: self.config.max_tokens,
            request_id: retry_request_id,
            template_version: crate::prompt::PROMPT_TEMPLATE_VERSION.to_string(),
            enable_thinking: None,
        };

        let raw_response = self.llm.chat(&retry_request).await.map_err(|e| {
            warn!(
                %session_id,
                %retry_request_id,
                error = %e,
                "L1 修复重试 LLM 调用失败（不再重试）"
            );
            RamariaError::llm(format!(
                "session {session_id} L1 修复重试 LLM 调用失败: {e}"
            ))
        })?;

        let retry_response_len = raw_response.chars().count();
        debug!(
            %session_id,
            %retry_request_id,
            retry_response_len,
            "L1 修复重试返回"
        );

        match self.parse_summary_json(&raw_response) {
            Ok(parsed) => {
                debug!(%session_id, %retry_request_id, "L1 修复重试解析成功");
                Ok(parsed)
            }
            Err(retry_error) => {
                warn!(
                    %session_id,
                    %request_id,
                    %retry_request_id,
                    first_response_len,
                    retry_response_len,
                    "L1 修复重试后仍解析失败"
                );
                Err(RamariaError::validation(format!(
                    "L1 摘要修复重试后仍解析失败（首轮: {first_error}；重试: {retry_error}）"
                )))
            }
        }
    }
}
