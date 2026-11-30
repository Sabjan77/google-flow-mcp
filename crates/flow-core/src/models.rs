use crate::credits::CreditQuote;
use crate::error::{FlowError, FlowResult};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Video,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AspectRatio {
    Landscape16x9,
    Portrait9x16,
    Square1x1,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelSpec {
    pub id: String,
    pub display_name: String,
    pub aliases: Vec<String>,
    pub kind: MediaKind,
    pub max_duration_secs: u32,
    pub max_reference_images: u8,
    pub supports_native_audio: bool,
    pub credits_per_second: u32,
    pub retired: bool,
    pub retirement_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelCatalog {
    pub models: Vec<ModelSpec>,
}

impl Default for ModelCatalog {
    /// Baseline catalog as of November 2026. Overridden at runtime by live Flow discovery.
    fn default() -> Self {
        Self {
            models: vec![
                ModelSpec {
                    id: "omni-1.2-flash".into(),
                    display_name: "Omni 1.2 Flash".into(),
                    aliases: vec!["omni-1.2".into(), "omni".into(), "default-video".into()],
                    kind: MediaKind::Video,
                    max_duration_secs: 15,
                    max_reference_images: 7,
                    supports_native_audio: true,
                    credits_per_second: 3,
                    retired: false,
                    retirement_note: None,
                },
                ModelSpec {
                    id: "veo-3.1-lite".into(),
                    display_name: "Veo 3.1 Lite".into(),
                    aliases: vec!["veo-lite".into(), "veo".into(), "fast".into()],
                    kind: MediaKind::Video,
                    max_duration_secs: 8,
                    max_reference_images: 3,
                    supports_native_audio: true,
                    credits_per_second: 2,
                    retired: false,
                    retirement_note: None,
                },
                ModelSpec {
                    id: "nano-banana-2.1".into(),
                    display_name: "Nano Banana 2.1".into(),
                    aliases: vec!["nano2".into(), "default-image".into()],
                    kind: MediaKind::Image,
                    max_duration_secs: 0,
                    max_reference_images: 10,
                    supports_native_audio: false,
                    credits_per_second: 0,
                    retired: false,
                    retirement_note: None,
                },
                ModelSpec {
                    id: "nano-banana-pro".into(),
                    display_name: "Nano Banana Pro".into(),
                    aliases: vec!["nano-pro".into()],
                    kind: MediaKind::Image,
                    max_duration_secs: 0,
                    max_reference_images: 10,
                    supports_native_audio: false,
                    credits_per_second: 0,
                    retired: false,
                    retirement_note: None,
                },
            ],
        }
    }
}

impl ModelCatalog {
    pub fn resolve(&self, query: &str) -> FlowResult<&ModelSpec> {
        let q = query.trim().to_ascii_lowercase();
        self.models
            .iter()
            .find(|m| {
                !m.retired
                    && (m.id.to_ascii_lowercase() == q
                        || m.display_name.to_ascii_lowercase() == q
                        || m.aliases.iter().any(|a| a.to_ascii_lowercase() == q))
            })
            .ok_or_else(|| FlowError::UnknownModel(query.to_string()))
    }

    pub fn quote(&self, model_query: &str, duration_secs: u32, resolution: &str) -> FlowResult<CreditQuote> {
        let spec = self.resolve(model_query)?;
        let clamped_dur = if spec.kind == MediaKind::Video {
            duration_secs.clamp(1, spec.max_duration_secs)
        } else {
            0
        };
        let estimated_credits = spec.credits_per_second.saturating_mul(clamped_dur);
        Ok(CreditQuote {
            model_id: spec.id.clone(),
            duration_secs: clamped_dur,
            resolution: resolution.to_string(),
            estimated_credits,
            is_billed: estimated_credits > 0,
            notes: if spec.kind == MediaKind::Image {
                "Image generation spends 0 Flow credits (counts toward daily image quota).".into()
            } else {
                format!(
                    "{} billed at {} credits/sec for {}s.",
                    spec.display_name, spec.credits_per_second, clamped_dur
                )
            },
        })
    }
}
