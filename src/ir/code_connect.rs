use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ir::{OccurrenceId, normalize_f32, normalize_f64, normalize_json_value};
use crate::limits::ReservationHandle;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CodeConnectLabel {
    #[default]
    Gpui,
    React,
    SwiftUi,
    KotlinCompose,
    Custom(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CodeConnectEntry {
    pub node_id: String,
    pub source: String,
    pub component_name: String,
    pub label: CodeConnectLabel,
    pub prop_map: BTreeMap<String, String>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub enum LintSeverity {
    #[default]
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LintIssue {
    pub rule: String,
    pub severity: LintSeverity,
    pub node_id: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub message: String,
    pub fix_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlapReport {
    pub a: OccurrenceId,
    pub b: OccurrenceId,
    pub intersection_area: f32,
    pub kind: String,
}

impl OverlapReport {
    pub fn normalize(&mut self) {
        self.intersection_area = normalize_f32(self.intersection_area);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiffKind {
    Added,
    Removed,
    Reparented,
    Reordered,
    Renamed,
    PropertyChanged,
    TokenChanged,
    CodeConnectChanged,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffChange {
    pub kind: DiffKind,
    pub node_id: String,
    pub property: Option<String>,
    pub before: Option<serde_json::Value>,
    pub after: Option<serde_json::Value>,
}

impl DiffChange {
    pub fn normalize(&mut self) {
        if let Some(v) = &mut self.before {
            normalize_json_value(v);
        }
        if let Some(v) = &mut self.after {
            normalize_json_value(v);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DiffReport {
    pub changes: Vec<DiffChange>,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DiffOptions {
    pub threshold: f32,
    pub ignore_aa: bool,
    pub include_diff_image: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            threshold: 0.1,
            ignore_aa: true,
            include_diff_image: false,
        }
    }
}

impl DiffOptions {
    pub fn normalize(&mut self) {
        self.threshold = normalize_f32(self.threshold);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PixelDiffReport {
    pub width: u32,
    pub height: u32,
    pub total_pixels: u64,
    pub changed_pixels: u64,
    pub diff_pct: f64,
    pub ssim: f64,
    pub diff_png: Option<Vec<u8>>,
    #[serde(skip)]
    pub budget_guard: ReservationHandle,
}

impl PixelDiffReport {
    pub fn normalize(&mut self) {
        self.diff_pct = normalize_f64(self.diff_pct);
        self.ssim = normalize_f64(self.ssim);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    #[serde(skip)]
    pub budget_guard: ReservationHandle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CapabilityDiagnostic {
    pub code: String,
    pub node_id: Option<String>,
    pub message: String,
}
