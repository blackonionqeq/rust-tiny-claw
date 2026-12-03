use crate::telemetry::json_exporter::JsonTraceExporter;
use crate::telemetry::otlp_exporter::OtlpTraceExporter;
use crate::telemetry::trace::TraceSpanRecord;
use std::env;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub trait TraceExporter: Send + Sync {
    fn export(&self, batch: &[TraceSpanRecord]) -> Result<(), TraceExportError>;

    fn shutdown(&self) -> Result<(), TraceExportError> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraceMode {
    Off,
    Json,
    Otlp,
    Both,
    Debug,
}

impl TraceMode {
    pub fn from_env_value(value: &str) -> Result<Self, TraceExportError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "off" => Ok(Self::Off),
            "json" => Ok(Self::Json),
            "otlp" => Ok(Self::Otlp),
            "both" => Ok(Self::Both),
            "debug" => Ok(Self::Debug),
            other => Err(TraceExportError::new(format!(
                "invalid TINY_CLAW_TRACE value: {other}"
            ))),
        }
    }

    pub fn is_debug(self) -> bool {
        self == Self::Debug
    }
}

#[derive(Debug, Clone)]
pub struct TraceExporterConfig {
    pub mode: TraceMode,
    pub trace_dir: PathBuf,
    pub otlp_endpoint: Option<String>,
    pub langfuse_public_key: Option<String>,
    pub langfuse_secret_key: Option<String>,
}

impl TraceExporterConfig {
    pub fn from_env(memory_root: &Path) -> Result<Self, TraceExportError> {
        let langfuse_base_url = non_empty_env("LANGFUSE_BASE_URL");
        let langfuse_public_key = non_empty_env("LANGFUSE_PUBLIC_KEY");
        let langfuse_secret_key = non_empty_env("LANGFUSE_SECRET_KEY");
        let langfuse_configured = langfuse_base_url.is_some()
            && langfuse_public_key.is_some()
            && langfuse_secret_key.is_some();
        let mode = match env::var("TINY_CLAW_TRACE") {
            Ok(value) => TraceMode::from_env_value(&value)?,
            Err(_) if langfuse_configured => TraceMode::Otlp,
            Err(_) => TraceMode::Off,
        };
        let trace_dir = memory_root.join("traces");
        let otlp_endpoint = non_empty_env("TINY_CLAW_OTLP_ENDPOINT").or_else(|| {
            langfuse_base_url
                .map(|base_url| format!("{}/api/public/otel", base_url.trim_end_matches('/')))
        });

        Ok(Self {
            mode,
            trace_dir,
            otlp_endpoint,
            langfuse_public_key,
            langfuse_secret_key,
        })
    }

    pub fn build_exporter(&self) -> Result<Option<Arc<dyn TraceExporter>>, TraceExportError> {
        match self.mode {
            TraceMode::Off => Ok(None),
            TraceMode::Json | TraceMode::Debug => {
                Ok(Some(Arc::new(JsonTraceExporter::new(&self.trace_dir))))
            }
            TraceMode::Otlp => Ok(Some(Arc::new(self.build_otlp_exporter()?))),
            TraceMode::Both => Ok(Some(Arc::new(FanOutTraceExporter::new(vec![
                Arc::new(JsonTraceExporter::new(&self.trace_dir)),
                Arc::new(self.build_otlp_exporter()?),
            ])))),
        }
    }

    fn build_otlp_exporter(&self) -> Result<OtlpTraceExporter, TraceExportError> {
        match (&self.langfuse_public_key, &self.langfuse_secret_key) {
            (Some(public_key), Some(secret_key)) => OtlpTraceExporter::new_langfuse(
                self.otlp_endpoint.clone(),
                public_key.clone(),
                secret_key.clone(),
            ),
            (None, None) => OtlpTraceExporter::new(self.otlp_endpoint.clone()),
            _ => Err(TraceExportError::new(
                "LANGFUSE_PUBLIC_KEY and LANGFUSE_SECRET_KEY must be configured together",
            )),
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub struct FanOutTraceExporter {
    exporters: Vec<Arc<dyn TraceExporter>>,
}

impl FanOutTraceExporter {
    pub fn new(exporters: Vec<Arc<dyn TraceExporter>>) -> Self {
        Self { exporters }
    }
}

impl TraceExporter for FanOutTraceExporter {
    fn export(&self, batch: &[TraceSpanRecord]) -> Result<(), TraceExportError> {
        let mut first_error = None;
        for exporter in &self.exporters {
            if let Err(error) = exporter.export(batch) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    fn shutdown(&self) -> Result<(), TraceExportError> {
        let mut first_error = None;
        for exporter in &self.exporters {
            if let Err(error) = exporter.shutdown() {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceExportError {
    message: String,
}

impl TraceExportError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for TraceExportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TraceExportError {}

impl From<std::io::Error> for TraceExportError {
    fn from(error: std::io::Error) -> Self {
        Self::new(error.to_string())
    }
}

impl From<serde_json::Error> for TraceExportError {
    fn from(error: serde_json::Error) -> Self {
        Self::new(error.to_string())
    }
}
