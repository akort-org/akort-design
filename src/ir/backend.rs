use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::DesignError;
use crate::ir::code_connect::CapabilityDiagnostic;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RenderBackend {
    #[default]
    Cpu,
    Auto,
    Gpu,
}

impl RenderBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Auto => "auto",
            Self::Gpu => "gpu",
        }
    }
}

impl fmt::Display for RenderBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RenderBackend {
    type Err = DesignError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let other = s.trim();
        if other.eq_ignore_ascii_case("cpu") {
            Ok(Self::Cpu)
        } else if other.eq_ignore_ascii_case("auto") {
            Ok(Self::Auto)
        } else if other.eq_ignore_ascii_case("gpu") {
            Ok(Self::Gpu)
        } else {
            Err(DesignError::InvalidParams(format!(
                "invalid render backend `{other}`: expected `auto`, `cpu`, or `gpu`"
            )))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResolvedRenderBackend {
    #[default]
    Cpu,
    Gpu,
}

impl ResolvedRenderBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

impl fmt::Display for ResolvedRenderBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ResolvedRenderBackend {
    type Err = DesignError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let other = s.trim();
        if other.eq_ignore_ascii_case("cpu") {
            Ok(Self::Cpu)
        } else if other.eq_ignore_ascii_case("gpu") {
            Ok(Self::Gpu)
        } else {
            Err(DesignError::InvalidParams(format!(
                "invalid resolved render backend `{other}`: expected `cpu` or `gpu`"
            )))
        }
    }
}

/// Whose rounding to reproduce: Figma's Export button or a plugin's `exportAsync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FigmaRounding {
    Export,
    Plugin,
}

impl FigmaRounding {
    pub const DEFAULT: Self = Self::Export;

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Plugin => "plugin",
        }
    }
}

impl Default for FigmaRounding {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for FigmaRounding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FigmaRounding {
    type Err = DesignError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let other = s.trim();
        if other.eq_ignore_ascii_case("export") {
            Ok(Self::Export)
        } else if other.eq_ignore_ascii_case("plugin") {
            Ok(Self::Plugin)
        } else {
            Err(DesignError::InvalidParams(format!(
                "invalid rounding `{other}`: expected `export` or `plugin`"
            )))
        }
    }
}

/// How a comparison renders its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RenderSettings {
    pub backend: RenderBackend,
    pub rounding: FigmaRounding,
}

pub fn gpu_fallback_diag(reason: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "GpuFallbackToCpu".to_owned(),
        node_id: None,
        message: format!("GPU backend unavailable ({reason}); fell back to CPU"),
    }
}

/// Said once by every render that the CPU draws, whether it was asked for or stepped in for the GPU.
///
/// It names the rules that only the GPU backend has, and shrinks as the CPU gets them.
pub fn cpu_approximation_diag() -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "CpuRenderApproximation".to_owned(),
        node_id: None,
        message: "the CPU backend only comes close to Figma's pixels in glass, whose blur reads the finished canvas where Figma draws once more what lies behind it, and in scales above 2 and renders that fell back to 1x, where it averages the samples of a texel before it blends them; the GPU backend has these rules".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_backend_defaults_displays_and_parses() {
        assert_eq!(RenderBackend::default(), RenderBackend::Cpu);
        for (variant, expected) in [
            (RenderBackend::Cpu, "cpu"),
            (RenderBackend::Auto, "auto"),
            (RenderBackend::Gpu, "gpu"),
        ] {
            assert_eq!(variant.as_str(), expected);
            assert_eq!(variant.to_string(), expected);
            assert_eq!(RenderBackend::from_str(expected).unwrap(), variant);
            assert_eq!(
                RenderBackend::from_str(&format!("  {}  ", expected.to_ascii_uppercase())).unwrap(),
                variant
            );
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(json, format!("\"{expected}\""));
            let round_trip: RenderBackend = serde_json::from_str(&json).unwrap();
            assert_eq!(round_trip, variant);
        }
        let err = RenderBackend::from_str("vulkan").unwrap_err();
        assert_eq!(
            err.to_string(),
            DesignError::InvalidParams(
                "invalid render backend `vulkan`: expected `auto`, `cpu`, or `gpu`".to_owned()
            )
            .to_string()
        );
    }

    #[test]
    fn resolved_render_backend_defaults_displays_and_parses() {
        assert_eq!(ResolvedRenderBackend::default(), ResolvedRenderBackend::Cpu);
        for (variant, expected) in [
            (ResolvedRenderBackend::Cpu, "cpu"),
            (ResolvedRenderBackend::Gpu, "gpu"),
        ] {
            assert_eq!(variant.as_str(), expected);
            assert_eq!(variant.to_string(), expected);
            assert_eq!(ResolvedRenderBackend::from_str(expected).unwrap(), variant);
            assert_eq!(
                ResolvedRenderBackend::from_str(&format!(" {} ", expected.to_ascii_uppercase()))
                    .unwrap(),
                variant
            );
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(json, format!("\"{expected}\""));
            let round_trip: ResolvedRenderBackend = serde_json::from_str(&json).unwrap();
            assert_eq!(round_trip, variant);
        }
        let err = ResolvedRenderBackend::from_str("auto").unwrap_err();
        assert_eq!(
            err.to_string(),
            DesignError::InvalidParams(
                "invalid resolved render backend `auto`: expected `cpu` or `gpu`".to_owned()
            )
            .to_string()
        );
    }

    #[test]
    fn figma_rounding_defaults_displays_and_parses() {
        assert_eq!(FigmaRounding::default(), FigmaRounding::Export);
        assert_eq!(
            RenderSettings::default(),
            RenderSettings {
                backend: RenderBackend::Cpu,
                rounding: FigmaRounding::DEFAULT,
            }
        );
        for (variant, expected) in [
            (FigmaRounding::Export, "export"),
            (FigmaRounding::Plugin, "plugin"),
        ] {
            assert_eq!(variant.as_str(), expected);
            assert_eq!(variant.to_string(), expected);
            assert_eq!(FigmaRounding::from_str(expected).unwrap(), variant);
            assert_eq!(
                FigmaRounding::from_str(&format!(" {} ", expected.to_ascii_uppercase())).unwrap(),
                variant
            );
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(json, format!("\"{expected}\""));
            let round_trip: FigmaRounding = serde_json::from_str(&json).unwrap();
            assert_eq!(round_trip, variant);
        }
        assert!(matches!(
            FigmaRounding::from_str("x"),
            Err(DesignError::InvalidParams(message))
                if message == "invalid rounding `x`: expected `export` or `plugin`"
        ));
    }

    #[test]
    fn gpu_fallback_diag_formats_expected_payload() {
        let diag = gpu_fallback_diag("no adapter");
        assert_eq!(diag.code, "GpuFallbackToCpu");
        assert_eq!(diag.node_id, None);
        assert_eq!(
            diag.message,
            "GPU backend unavailable (no adapter); fell back to CPU"
        );
    }
}
