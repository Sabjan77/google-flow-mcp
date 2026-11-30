use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DefectKind {
    CharacterDrift,
    AnatomyOrHands,
    UnwantedObject,
    CameraPacing,
    TextGarbling,
    AudioDesyncOrCutoff,
    FrozenOrBlackFrames,
    LightingContinuity,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct VisualDefect {
    pub kind: DefectKind,
    pub start_sec: f64,
    pub end_sec: f64,
    pub grid_tile: Option<String>,
    pub observation: String,
    pub desired_fix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CorrectionStrategy {
    /// Keep clean prefix [0..cut_sec], extract last good frame, regenerate remainder.
    TrimAndExtend,
    /// Use Flow's video-to-video object add/remove or localized edit on the existing clip.
    V2vEdit,
    /// Re-roll from scratch using the same Ingredients + prompt delta (new or locked seed).
    SeedLockedPromptDelta,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct CorrectionPlan {
    pub clip_id: String,
    pub strategy: CorrectionStrategy,
    pub cut_at_sec: Option<f64>,
    pub regenerate_duration_secs: u32,
    pub prompt_delta: String,
    pub keep_ingredients: bool,
    pub rationale: String,
}

impl CorrectionPlan {
    /// Deterministic directorial planner mapping agent visual critique into the cheapest effective repair.
    pub fn formulate(clip_id: &str, total_duration_secs: f64, defect: &VisualDefect) -> Self {
        let clean_prefix = (defect.start_sec - 0.35).max(0.0);
        let remaining = (total_duration_secs - clean_prefix).ceil().max(2.0) as u32;

        // If the defect is an isolated object issue, V2V edit preserves camera & timing.
        if defect.kind == DefectKind::UnwantedObject {
            return Self {
                clip_id: clip_id.to_string(),
                strategy: CorrectionStrategy::V2vEdit,
                cut_at_sec: None,
                regenerate_duration_secs: total_duration_secs.ceil().max(1.0) as u32,
                prompt_delta: format!("Localized V2V edit: {}", defect.desired_fix),
                keep_ingredients: true,
                rationale: "Unwanted object defects preserve good motion best via Flow V2V edit.".into(),
            };
        }

        // If at least 2.5s of clean footage exists before the defect, Trim + Extend saves credits.
        if clean_prefix >= 2.5
            && matches!(
                defect.kind,
                DefectKind::CharacterDrift
                    | DefectKind::AnatomyOrHands
                    | DefectKind::FrozenOrBlackFrames
                    | DefectKind::AudioDesyncOrCutoff
            )
        {
            return Self {
                clip_id: clip_id.to_string(),
                strategy: CorrectionStrategy::TrimAndExtend,
                cut_at_sec: Some((clean_prefix * 100.0).round() / 100.0),
                regenerate_duration_secs: remaining,
                prompt_delta: format!(
                    "Continue smoothly from handoff frame; fix {:?}: {}",
                    defect.kind, defect.desired_fix
                ),
                keep_ingredients: true,
                rationale: format!(
                    "Preserves {:.2}s of verified clean footage and regenerates only {}s.",
                    clean_prefix, remaining
                ),
            };
        }

        // Otherwise defect starts too early or affects global camera/lighting: full prompt-delta re-roll.
        Self {
            clip_id: clip_id.to_string(),
            strategy: CorrectionStrategy::SeedLockedPromptDelta,
            cut_at_sec: None,
            regenerate_duration_secs: total_duration_secs.ceil().max(1.0) as u32,
            prompt_delta: format!("Prompt delta ({:?}): {}", defect.kind, defect.desired_fix),
            keep_ingredients: true,
            rationale: "Defect occurs near clip start or affects global framing; full prompt-delta re-roll recommended.".into(),
        }
    }
}
