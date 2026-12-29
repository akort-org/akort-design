use std::fmt;
use std::path::PathBuf;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

/// The kernel that shadows, layer blurs and background blurs weigh with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BlurKernel {
    /// Figma's, in cells of its own.
    #[default]
    Tent,
    /// A smooth look that does not match Figma's pixels; its sigma is half the radius, and it ends at three times that.
    Gaussian,
}

impl BlurKernel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tent => "tent",
            Self::Gaussian => "gaussian",
        }
    }

    /// How far a blur of this radius spreads a point, in the unit of the radius.
    pub fn reach(self, radius: f32) -> f32 {
        match self {
            Self::Tent => radius,
            Self::Gaussian => 1.5 * radius,
        }
    }
}

impl fmt::Display for BlurKernel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BlurKernel {
    type Err = DesignError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let other = s.trim();
        if other.eq_ignore_ascii_case("tent") {
            Ok(Self::Tent)
        } else if other.eq_ignore_ascii_case("gaussian") {
            Ok(Self::Gaussian)
        } else {
            Err(DesignError::InvalidParams(format!(
                "invalid blur kernel `{other}`: expected `tent` or `gaussian`"
            )))
        }
    }
}

/// How blurs and gradients look; only the default matches Figma's pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BlurLook {
    #[serde(rename = "blur_kernel")]
    pub kernel: BlurKernel,
    /// Whether gradients, shadows and blurs carry Figma's noise.
    pub dither: bool,
}

impl BlurLook {
    pub const DEFAULT: Self = Self {
        kernel: BlurKernel::Tent,
        dither: true,
    };

    /// What a result has to name: any look but the default.
    pub fn changed(self) -> Option<Self> {
        (self != Self::DEFAULT).then_some(self)
    }

    pub fn is_gaussian(self) -> bool {
        self.kernel == BlurKernel::Gaussian
    }
}

impl Default for BlurLook {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Which color font renders emoji glyphs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum EmojiSource {
    /// Apple Color Emoji first, then Noto Color Emoji, then any other installed color font.
    #[default]
    Auto,
    /// Only Apple Color Emoji (Figma's default; proprietary and not bundled).
    Apple,
    /// Only Noto Color Emoji.
    Noto,
    /// Only the color font file at this path.
    FontFile(PathBuf),
}

impl fmt::Display for EmojiSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auto => f.write_str("auto"),
            Self::Apple => f.write_str("apple"),
            Self::Noto => f.write_str("noto"),
            Self::FontFile(path) => write!(f, "{}", path.display()),
        }
    }
}

impl FromStr for EmojiSource {
    type Err = DesignError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(DesignError::InvalidParams(
                "invalid emoji source ``: expected `auto`, `apple`, `noto`, or a font file path"
                    .to_owned(),
            ));
        }
        if trimmed.eq_ignore_ascii_case("auto") {
            Ok(Self::Auto)
        } else if trimmed.eq_ignore_ascii_case("apple") {
            Ok(Self::Apple)
        } else if trimmed.eq_ignore_ascii_case("noto") {
            Ok(Self::Noto)
        } else {
            Ok(Self::FontFile(PathBuf::from(s)))
        }
    }
}

#[derive(Serialize)]
struct EmojiFileSer<'a> {
    file: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmojiFileDe {
    file: PathBuf,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EmojiSourceDe {
    Name(String),
    File(EmojiFileDe),
}

impl Serialize for EmojiSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::Apple => serializer.serialize_str("apple"),
            Self::Noto => serializer.serialize_str("noto"),
            Self::FontFile(path) => match path.to_str() {
                Some(file) => EmojiFileSer { file }.serialize(serializer),
                None => Err(serde::ser::Error::custom(
                    "emoji font path is not valid UTF-8",
                )),
            },
        }
    }
}

impl<'de> Deserialize<'de> for EmojiSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match EmojiSourceDe::deserialize(deserializer)? {
            EmojiSourceDe::Name(raw) => raw.parse().map_err(serde::de::Error::custom),
            EmojiSourceDe::File(EmojiFileDe { file }) => {
                if file.as_os_str().is_empty() {
                    Err(serde::de::Error::custom(
                        "emoji font path must not be empty",
                    ))
                } else {
                    Ok(Self::FontFile(file))
                }
            }
        }
    }
}

/// How a comparison renders its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RenderSettings {
    pub backend: RenderBackend,
    pub rounding: FigmaRounding,
    pub look: BlurLook,
}

pub fn gpu_fallback_diag(reason: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "GpuFallbackToCpu".to_owned(),
        node_id: None,
        message: format!("GPU backend unavailable ({reason}); fell back to CPU"),
    }
}

/// Said once by a render that the CPU draws if it holds something that only the GPU backend draws by Figma's rules.
pub fn cpu_approximation_diag() -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "CpuRenderApproximation".to_owned(),
        node_id: None,
        message: "the CPU backend only comes close to Figma's pixels in icons that are drawn as SVG pictures, whose edges it antialiases in its own way and not in four passes".to_owned(),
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
                look: BlurLook::DEFAULT,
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
    fn a_look_defaults_to_figmas_and_is_named_only_when_it_differs() {
        let figma = BlurLook::default();
        assert_eq!((figma.kernel, figma.dither), (BlurKernel::Tent, true));
        assert_eq!(figma.changed(), None);
        let smooth = BlurLook {
            kernel: " Gaussian ".parse().unwrap(),
            dither: false,
        };
        assert_eq!(smooth.changed(), Some(smooth));
        let json = serde_json::to_string(&smooth).unwrap();
        assert_eq!(json, r#"{"blur_kernel":"gaussian","dither":false}"#);
        assert_eq!(serde_json::from_str::<BlurLook>(&json).unwrap(), smooth);
        for kernel in [BlurKernel::Tent, BlurKernel::Gaussian] {
            assert_eq!(kernel.to_string().parse::<BlurKernel>().unwrap(), kernel);
        }
        assert!(matches!(
            BlurKernel::from_str("box"),
            Err(DesignError::InvalidParams(message))
                if message == "invalid blur kernel `box`: expected `tent` or `gaussian`"
        ));
    }

    #[test]
    fn emoji_source_defaults_displays_parses_and_roundtrips_json() {
        assert_eq!(EmojiSource::default(), EmojiSource::Auto);
        for (variant, expected_display, expected_json) in [
            (EmojiSource::Auto, "auto", r#""auto""#),
            (EmojiSource::Apple, "apple", r#""apple""#),
            (EmojiSource::Noto, "noto", r#""noto""#),
            (
                EmojiSource::FontFile(PathBuf::from("/tmp/MyEmoji.ttf")),
                "/tmp/MyEmoji.ttf",
                r#"{"file":"/tmp/MyEmoji.ttf"}"#,
            ),
        ] {
            assert_eq!(variant.to_string(), expected_display);
            assert_eq!(EmojiSource::from_str(expected_display).unwrap(), variant);
            let json = serde_json::to_string(&variant).unwrap();
            assert_eq!(json, expected_json);
            let round_trip: EmojiSource = serde_json::from_str(&json).unwrap();
            assert_eq!(round_trip, variant);
        }
        assert_eq!(
            EmojiSource::from_str(" Apple ").unwrap(),
            EmojiSource::Apple
        );
        assert_eq!(EmojiSource::from_str("NOTO").unwrap(), EmojiSource::Noto);
        assert!(matches!(
            EmojiSource::from_str("   "),
            Err(DesignError::InvalidParams(_))
        ));

        for name in ["apple", "noto", "auto", " Apple ", "/tmp/MyEmoji.ttf"] {
            let file = EmojiSource::FontFile(PathBuf::from(name));
            let json = serde_json::to_string(&file).unwrap();
            let round_trip: EmojiSource = serde_json::from_str(&json).unwrap();
            assert_eq!(round_trip, file, "FontFile({name:?}) must stay a FontFile");
        }
        assert_eq!(
            serde_json::from_str::<EmojiSource>(r#""/tmp/MyEmoji.ttf""#).unwrap(),
            EmojiSource::FontFile(PathBuf::from("/tmp/MyEmoji.ttf"))
        );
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
