#![forbid(unsafe_code)]

//! Pure core ported from `open-sse/utils/ollamaTransform.js`:
//! the SSE-line → Ollama-NDJSON state machine behind
//! `transformToOllama`'s TransformStream. Stream plumbing stays
//! JS; feed text chunks in, drain NDJSON lines out.

use serde_json::{Value, json};

use crate::upstream_body::{BodyReadError, SseLineBuffer};

/// Stateful transform mirroring the JS closure
/// (`buffer`, `pendingToolCalls` keyed by tool-call index).
pub struct OllamaTransform {
    buffer: SseLineBuffer,
    /// Oversize-line error deferred until frames completed
    /// before it have been returned (see `SseLineBuffer`).
    pending_error: Option<BodyReadError>,
    pending: Vec<Option<Value>>,
    model: String,
}

impl OllamaTransform {
    pub fn new(model: &str) -> Self {
        Self {
            buffer: SseLineBuffer::new(),
            pending_error: None,
            pending: Vec::new(),
            model: model.to_string(),
        }
    }

    /// `transform(chunk)`: appends text, processes complete
    /// lines, returns the NDJSON output lines produced. A line
    /// over [`crate::upstream_body::MAX_SSE_LINE_BYTES`] is an
    /// error (never a truncated line); output completed before
    /// it is returned first and the error surfaces on the next
    /// `push`/`flush`.
    pub fn push(&mut self, chunk: &str) -> Result<Vec<String>, BodyReadError> {
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        let push = self.buffer.push(chunk);
        let mut out = Vec::new();
        for line in &push.lines {
            self.process_line(line, &mut out);
        }
        match push.error {
            Some(error) if out.is_empty() => Err(error),
            Some(error) => {
                self.pending_error = Some(error);
                Ok(out)
            }
            None => Ok(out),
        }
    }

    /// `flush(controller)`: always emits the terminal done line,
    /// unless an oversize line already failed the stream.
    pub fn flush(&mut self) -> Result<String, BodyReadError> {
        if let Some(error) = self.pending_error.take() {
            return Err(error);
        }
        self.buffer.finish()?;
        Ok(self.end_line())
    }

    fn end_line(&self) -> String {
        format!(
            "{}\n",
            json!({"model": self.model, "message": {"role": "assistant", "content": ""}, "done": true})
        )
    }

    fn process_line(&mut self, line: &str, out: &mut Vec<String>) {
        if !line.starts_with("data:") {
            return;
        }
        let data = line[5..].trim();
        if data == "[DONE]" {
            out.push(self.end_line());
            return;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(data) else {
            return;
        };
        let choice = parsed.get("choices").and_then(|c| c.get(0));
        let delta = choice
            .and_then(|ch| ch.get("delta"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let content = delta
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in tool_calls {
                let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if idx >= self.pending.len() {
                    self.pending.resize_with(idx + 1, || None);
                }
                if self.pending[idx].is_none() {
                    self.pending[idx] = Some(json!({
                        "id": tc.get("id").cloned().unwrap_or(Value::Null),
                        "function": {"name": "", "arguments": ""},
                    }));
                }
                let entry = self.pending[idx].as_mut().unwrap();
                if let Some(name) = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                {
                    let cur = entry["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    entry["function"]["name"] = json!(format!("{cur}{name}"));
                }
                if let Some(args) = tc
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(Value::as_str)
                {
                    let cur = entry["function"]["arguments"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    entry["function"]["arguments"] = json!(format!("{cur}{args}"));
                }
            }
        }

        if !content.is_empty() {
            out.push(format!(
                "{}\n",
                json!({"model": self.model, "message": {"role": "assistant", "content": content}, "done": false})
            ));
        }

        let finish = choice
            .and_then(|ch| ch.get("finish_reason"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if finish == "tool_calls" || finish == "stop" {
            let calls: Vec<Value> = self.pending.iter().filter_map(|p| p.clone()).collect();
            if !calls.is_empty() {
                let formatted: Vec<Value> = calls
                    .iter()
                    .map(|tc| {
                        let args_str = tc["function"]["arguments"].as_str().unwrap_or("{}");
                        let args: Value =
                            serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
                        json!({"function": {"name": tc["function"]["name"], "arguments": args}})
                    })
                    .collect();
                out.push(format!(
                    "{}\n",
                    json!({"model": self.model, "message": {"role": "assistant", "content": "", "tool_calls": formatted}, "done": true})
                ));
                self.pending.clear();
            } else if finish == "stop" {
                out.push(self.end_line());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream_body::MAX_SSE_LINE_BYTES;

    #[test]
    fn oversize_line_errors_and_prior_output_is_kept() {
        let mut t = OllamaTransform::new("m");
        // Complete line first, then a newline-free oversize line
        // in the same chunk: output is returned, error deferred.
        let chunk = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"Hi\"}}}}]}}\n{}",
            "x".repeat(MAX_SSE_LINE_BYTES + 1)
        );
        let out = t.push(&chunk).unwrap();
        assert_eq!(out.len(), 1);
        let err = t.flush().unwrap_err();
        assert!(err.is_too_large(), "{err}");
        // Under-cap partial line still just buffers.
        let mut t = OllamaTransform::new("m");
        assert!(t.push("data: {partial").unwrap().is_empty());
        assert!(t.flush().unwrap().contains("\"done\":true"));
    }
}
