use crate::telemetry::exporter::{TraceExportError, TraceExporter};
use crate::telemetry::trace::{
    TraceAttribute, TraceAttributeValue, TraceEvent, TraceSpanRecord, TraceStatus,
};
use reqwest::blocking::Client;
use reqwest::header::HeaderValue;
use serde_json::{Value, json};
use std::time::Duration;

const SERVICE_NAME: &str = "rust-tiny-claw";
const INGESTION_VERSION: &str = "4";

pub struct OtlpTraceExporter {
    endpoint: String,
    client: Client,
    basic_auth: Option<(String, String)>,
}

impl OtlpTraceExporter {
    pub fn new(endpoint: Option<String>) -> Result<Self, TraceExportError> {
        let endpoint = endpoint
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| TraceExportError::new("TINY_CLAW_OTLP_ENDPOINT is required"))?;
        Ok(Self {
            endpoint: normalize_traces_endpoint(&endpoint),
            client: Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| TraceExportError::new(error.to_string()))?,
            basic_auth: None,
        })
    }

    pub fn new_langfuse(
        endpoint: Option<String>,
        public_key: String,
        secret_key: String,
    ) -> Result<Self, TraceExportError> {
        if public_key.trim().is_empty() || secret_key.trim().is_empty() {
            return Err(TraceExportError::new(
                "Langfuse public and secret keys cannot be empty",
            ));
        }
        let mut exporter = Self::new(endpoint)?;
        exporter.basic_auth = Some((public_key, secret_key));
        Ok(exporter)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

impl TraceExporter for OtlpTraceExporter {
    fn export(&self, batch: &[TraceSpanRecord]) -> Result<(), TraceExportError> {
        if batch.is_empty() {
            return Ok(());
        }

        let mut request = self
            .client
            .post(&self.endpoint)
            .header("content-type", "application/json")
            .json(&otlp_payload(batch));
        if let Some((public_key, secret_key)) = &self.basic_auth {
            request = request.basic_auth(public_key, Some(secret_key)).header(
                "x-langfuse-ingestion-version",
                HeaderValue::from_static(INGESTION_VERSION),
            );
        }

        let response = request
            .send()
            .map_err(|error| TraceExportError::new(format!("OTLP export failed: {error}")))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }

        let body = response.text().unwrap_or_default();
        Err(TraceExportError::new(format!(
            "OTLP export returned {status}: {}",
            compact_response(&body)
        )))
    }
}

fn otlp_payload(batch: &[TraceSpanRecord]) -> Value {
    let spans = batch.iter().map(otlp_span).collect::<Vec<_>>();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [{
                    "key": "service.name",
                    "value": { "stringValue": SERVICE_NAME }
                }]
            },
            "scopeSpans": [{
                "scope": {
                    "name": SERVICE_NAME,
                    "version": env!("CARGO_PKG_VERSION")
                },
                "spans": spans
            }]
        }]
    })
}

fn otlp_span(span: &TraceSpanRecord) -> Value {
    let attributes = langfuse_attributes(span)
        .iter()
        .map(otlp_attribute)
        .collect::<Vec<_>>();
    let events = span.events.iter().map(otlp_event).collect::<Vec<_>>();
    let (status_code, status_message) = match &span.status {
        TraceStatus::Ok => (1, None),
        TraceStatus::Error { message } => (2, Some(message.as_str())),
    };
    let mut value = json!({
        "traceId": format!("{:032x}", span.trace_id.0),
        "spanId": format!("{:016x}", span.span_id.0),
        "name": span.name,
        "kind": 1,
        "startTimeUnixNano": span.start_time_unix_nano.to_string(),
        "endTimeUnixNano": span.end_time_unix_nano.to_string(),
        "attributes": attributes,
        "events": events,
        "status": {
            "code": status_code,
            "message": status_message
        }
    });
    if let Some(parent_span_id) = span.parent_span_id {
        value["parentSpanId"] = json!(format!("{:016x}", parent_span_id.0));
    }
    value
}

fn langfuse_attributes(span: &TraceSpanRecord) -> Vec<TraceAttribute> {
    let mut attributes = span.attributes.clone();
    let observation_type = match span.name.as_str() {
        "Agent.Run" => "agent",
        "Agent.Turn" | "Context.Compaction" => "chain",
        name if name.starts_with("LLM.") => "generation",
        "Tool.Execute" => "tool",
        _ => "span",
    };
    push_if_missing(
        &mut attributes,
        TraceAttribute::new("langfuse.observation.type", observation_type),
    );

    if span.parent_span_id.is_none() {
        push_if_missing(
            &mut attributes,
            TraceAttribute::new("langfuse.trace.name", span.name.clone()),
        );
    }
    if observation_type == "generation" {
        let model = std::env::var("TINY_CLAW_MODEL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(TraceAttributeValue::String)
            .or_else(|| attribute_value(&attributes, "provider.name").cloned());
        if let Some(model) = model {
            push_if_missing(
                &mut attributes,
                TraceAttribute::new("langfuse.observation.model.name", model),
            );
        }
        let usage = json!({
            "input": attribute_i64(&attributes, "llm.usage.prompt_tokens"),
            "output": attribute_i64(&attributes, "llm.usage.completion_tokens"),
            "total": attribute_i64(&attributes, "llm.usage.total_tokens")
        });
        if usage
            .as_object()
            .is_some_and(|values| values.values().any(|v| !v.is_null()))
        {
            push_if_missing(
                &mut attributes,
                TraceAttribute::new("langfuse.observation.usage_details", usage.to_string()),
            );
        }
    }
    if observation_type == "tool" {
        copy_attribute(
            &mut attributes,
            "tool.arguments.preview",
            "langfuse.observation.input",
        );
        copy_attribute(
            &mut attributes,
            "tool.output.preview",
            "langfuse.observation.output",
        );
    }
    attributes
}

fn push_if_missing(attributes: &mut Vec<TraceAttribute>, attribute: TraceAttribute) {
    if !attributes.iter().any(|item| item.key == attribute.key) {
        attributes.push(attribute);
    }
}

fn copy_attribute(attributes: &mut Vec<TraceAttribute>, source: &str, target: &str) {
    if let Some(value) = attribute_value(attributes, source).cloned() {
        push_if_missing(attributes, TraceAttribute::new(target, value));
    }
}

fn attribute_value<'a>(
    attributes: &'a [TraceAttribute],
    key: &str,
) -> Option<&'a TraceAttributeValue> {
    attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .map(|attribute| &attribute.value)
}

fn attribute_i64(attributes: &[TraceAttribute], key: &str) -> Option<i64> {
    match attribute_value(attributes, key) {
        Some(TraceAttributeValue::I64(value)) => Some(*value),
        _ => None,
    }
}

fn otlp_attribute(attribute: &TraceAttribute) -> Value {
    json!({
        "key": attribute.key,
        "value": otlp_attribute_value(&attribute.value)
    })
}

fn otlp_attribute_value(value: &TraceAttributeValue) -> Value {
    match value {
        TraceAttributeValue::String(value) => json!({ "stringValue": value }),
        TraceAttributeValue::Bool(value) => json!({ "boolValue": value }),
        TraceAttributeValue::I64(value) => json!({ "intValue": value.to_string() }),
        TraceAttributeValue::F64(value) => json!({ "doubleValue": value }),
    }
}

fn otlp_event(event: &TraceEvent) -> Value {
    json!({
        "name": event.name,
        "timeUnixNano": event.time_unix_nano.to_string(),
        "attributes": event.attributes.iter().map(otlp_attribute).collect::<Vec<_>>()
    })
}

fn compact_response(body: &str) -> String {
    let compact = body.split_whitespace().collect::<Vec<_>>().join(" ");
    compact.chars().take(512).collect()
}

pub fn normalize_traces_endpoint(endpoint: &str) -> String {
    let endpoint = endpoint.trim().trim_end_matches('/');
    if endpoint.ends_with("/v1/traces") {
        endpoint.to_string()
    } else {
        format!("{endpoint}/v1/traces")
    }
}

#[cfg(test)]
mod tests {
    use super::{langfuse_attributes, normalize_traces_endpoint, otlp_payload};
    use crate::telemetry::{
        SpanId, TraceAttribute, TraceAttributeValue, TraceId, TraceSpanRecord, TraceStatus,
    };

    #[test]
    fn normalizes_generic_otlp_endpoint_to_trace_path() {
        assert_eq!(
            normalize_traces_endpoint("http://localhost:4318"),
            "http://localhost:4318/v1/traces"
        );
        assert_eq!(
            normalize_traces_endpoint("http://localhost:4318/v1/traces"),
            "http://localhost:4318/v1/traces"
        );
    }

    #[test]
    fn maps_internal_spans_to_otlp_json_and_langfuse_attributes() {
        let span = TraceSpanRecord {
            trace_id: TraceId(1),
            span_id: SpanId(2),
            parent_span_id: Some(SpanId(3)),
            name: "LLM.Action".to_string(),
            start_time_unix_nano: 10,
            end_time_unix_nano: 20,
            attributes: vec![
                TraceAttribute::new("provider.name", "openai-compatible"),
                TraceAttribute::new("llm.usage.prompt_tokens", 7_u64),
                TraceAttribute::new("llm.usage.completion_tokens", 5_u64),
                TraceAttribute::new("llm.usage.total_tokens", 12_u64),
            ],
            events: Vec::new(),
            status: TraceStatus::Ok,
        };

        let payload = otlp_payload(std::slice::from_ref(&span));
        let mapped = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(mapped["traceId"], "00000000000000000000000000000001");
        assert_eq!(mapped["spanId"], "0000000000000002");
        assert_eq!(mapped["parentSpanId"], "0000000000000003");
        assert_eq!(mapped["startTimeUnixNano"], "10");

        let attributes = langfuse_attributes(&span);
        assert!(attributes.iter().any(|attribute| {
            attribute.key == "langfuse.observation.type"
                && attribute.value == TraceAttributeValue::String("generation".to_string())
        }));
        assert!(attributes.iter().any(|attribute| {
            attribute.key == "langfuse.observation.usage_details"
                && matches!(&attribute.value, TraceAttributeValue::String(value) if value.contains("\"total\":12"))
        }));
    }
}
