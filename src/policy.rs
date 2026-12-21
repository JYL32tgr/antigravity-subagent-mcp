//! Model selection, ToS compliance guardrails, and Nano Banana media detection policies.

use regex::Regex;
use serde_json::{json, Value};
use std::fmt;
use std::sync::OnceLock;

pub const DEFAULT_MODEL_FAMILY: &str = "helium";
pub const DEFAULT_EFFORT: &str = "high";
pub const DEFAULT_MODEL_SLUG: &str = "gemini-helium-high";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyError {
    Model(String),
    Compliance(String),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PolicyError::Model(msg) | PolicyError::Compliance(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for PolicyError {}

#[derive(Debug, Clone, Copy)]
pub struct ModelFamilySpec {
    pub family: &'static str,
    pub display_name: &'static str,
    pub slug_prefix: &'static str,
    pub efforts: &'static [&'static str],
    /// `None` indicates a fixed-effort model (no effort suffix / override allowed).
    pub default_effort: Option<&'static str>,
    pub fixed_slug: Option<&'static str>,
    pub notes: &'static str,
}

pub const ALLOWED_FAMILIES: &[ModelFamilySpec] = &[
    ModelFamilySpec {
        family: "helium",
        display_name: "Gemini Helium",
        slug_prefix: "gemini-helium",
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: Some("high"),
        fixed_slug: None,
        notes: "Default family. Follows official Antigravity default thinking level (High).",
    },
    ModelFamilySpec {
        family: "neon",
        display_name: "Gemini Neon",
        slug_prefix: "gemini-4-neon",
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: Some("medium"),
        fixed_slug: None,
        notes: "Flagship Gemini reasoning model (requires paid Google AI Pro, Ultra, or Workspace/Enterprise plan).",
    },
    ModelFamilySpec {
        family: "hydrogen",
        display_name: "Gemini Hydrogen",
        slug_prefix: "gemini-4-hydrogen",
        efforts: &["low", "medium", "high", "xhigh"],
        default_effort: Some("medium"),
        fixed_slug: None,
        notes: "Fast Gemini model available on all plans.",
    },
    ModelFamilySpec {
        family: "orchestrator-neon",
        display_name: "Orchestrator (Neon)",
        slug_prefix: "gemini-pro-orchestrator-neon",
        efforts: &[],
        default_effort: None,
        fixed_slug: Some("gemini-pro-orchestrator-neon"),
        notes: "Fixed-effort Orchestrator pairing Gemini Neon planner with Gemini Hydrogen executor.",
    },
];

const BLOCKED_CARBON_EXACT: &[&str] = &[
    "gemini-pro-orchestrator",
    "orchestrator",
    "orchestrator (carbon)",
    "orchestrator-carbon",
    "carbon-orchestrator",
];

const NON_GEMINI_PREFIXES: &[&str] = &[
    "claude",
    "anthropic",
    "gpt",
    "openai",
    "o1",
    "o3",
    "o4",
    "llama",
    "mistral",
    "deepseek",
    "qwen",
];

const KNOWN_EXTRA_GEMINI_SLUGS: &[&str] = &[
    "gemini-4-argon",
    "gemini-3-8-flash",
    "gemini-3-7-flash",
    "gemini-3-6-flash",
    "gemini-3-1-pro",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    pub slug: String,
    pub family: String,
    pub display_name: String,
    pub effort: Option<String>,
    pub is_orchestrator: bool,
}

fn find_family(key: &str) -> Option<&'static ModelFamilySpec> {
    ALLOWED_FAMILIES.iter().find(|s| s.family == key)
}

fn map_family_alias(norm: &str) -> Option<&'static str> {
    match norm {
        "helium" | "gemini-helium" | "gemini helium" => Some("helium"),
        "neon" | "gemini-neon" | "gemini neon" | "gemini-4-neon" | "gemini 4 neon" => Some("neon"),
        "hydrogen" | "gemini-hydrogen" | "gemini hydrogen" | "gemini-4-hydrogen"
        | "gemini 4 hydrogen" => Some("hydrogen"),
        "orchestrator-neon"
        | "orchestrator (neon)"
        | "gemini-pro-orchestrator-neon"
        | "neon-orchestrator" => Some("orchestrator-neon"),
        _ => None,
    }
}

fn collapse_spaces_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn normalize_effort(effort: Option<&str>) -> Result<Option<String>, PolicyError> {
    let raw = match effort {
        Some(v) => v,
        None => return Ok(None),
    };
    let cleaned = collapse_spaces_lower(raw);
    if cleaned.is_empty() {
        return Ok(None);
    }
    let mapped = match cleaned.as_str() {
        "none" | "min" | "minimal" | "low" | "l" => "low",
        "medium" | "med" | "m" => "medium",
        "high" | "h" => "high",
        "xhigh" | "extra" | "extra-high" | "extra_high" | "extra high" | "max" | "maximum" => {
            "xhigh"
        }
        _ => {
            return Err(PolicyError::Model(format!(
                "Unsupported thinking effort {raw:?}. Allowed values: low, medium, high, xhigh (aliases: none/min -> low, extra/max -> xhigh)."
            )));
        }
    };
    Ok(Some(mapped.to_string()))
}

fn format_effort_label(effort: &str) -> String {
    if effort == "xhigh" {
        "XHigh".to_string()
    } else {
        let mut chars = effort.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    }
}

fn check_blocked_model_string(raw: &str) -> Result<(), PolicyError> {
    let norm = collapse_spaces_lower(raw);
    let norm_hyphen = norm.replace(['_', ' '], "-");

    if norm.contains("carbon")
        || BLOCKED_CARBON_EXACT.contains(&norm.as_str())
        || BLOCKED_CARBON_EXACT.contains(&norm_hyphen.as_str())
    {
        return Err(PolicyError::Model(format!(
            "Model {raw:?} is strictly blocked by policy (Gemini Carbon and Orchestrator (Carbon) are disabled). \
Use 'helium' (default, High), 'neon', 'hydrogen', or 'orchestrator-neon' instead."
        )));
    }

    for prefix in NON_GEMINI_PREFIXES {
        if norm.starts_with(prefix) || norm_hyphen.starts_with(prefix) {
            return Err(PolicyError::Model(format!(
                "Model {raw:?} is not permitted: this MCP server only delegates to Gemini models. \
Use 'helium' (default, High), 'neon', 'hydrogen', or 'orchestrator-neon'."
            )));
        }
    }

    Ok(())
}

fn display_label_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(.+?)\s*\((low|medium|high|xhigh|extra(?:[\s_-]?high)?)\)\s*$")
            .expect("valid display label regex")
    })
}

fn slug_with_effort_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(gemini-(?:4-)?(?:helium|neon|hydrogen))-(low|medium|high|xhigh|extra(?:[_-]?high)?)$")
            .expect("valid slug regex")
    })
}

/// Resolve caller model and effort inputs into a compliant Gemini CLI model slug.
///
/// Defaults to `gemini-helium-high` (matching official Antigravity defaults).
/// Strictly rejects all Carbon variants (including `gemini-pro-orchestrator`) and non-Gemini models.
pub fn resolve_model_and_effort(
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<ResolvedModel, PolicyError> {
    let norm_effort = normalize_effort(effort)?;

    let raw_model = match model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(m) => m,
        None => {
            let spec = find_family(DEFAULT_MODEL_FAMILY).expect("default family exists");
            let chosen = norm_effort.as_deref().unwrap_or(DEFAULT_EFFORT);
            if !spec.efforts.contains(&chosen) {
                return Err(PolicyError::Model(format!(
                    "Effort {chosen:?} is not supported for {}. Available: {}.",
                    spec.display_name,
                    spec.efforts.join(", ")
                )));
            }
            return Ok(ResolvedModel {
                slug: format!("{}-{chosen}", spec.slug_prefix),
                family: spec.family.to_string(),
                display_name: format!("{} ({})", spec.display_name, format_effort_label(chosen)),
                effort: Some(chosen.to_string()),
                is_orchestrator: false,
            });
        }
    };

    check_blocked_model_string(raw_model)?;

    // 1. Display label format, e.g. "Gemini Neon (Extra)"
    let mut base_model = raw_model.to_string();
    let mut embedded_effort: Option<String> = None;
    if let Some(caps) = display_label_re().captures(raw_model) {
        base_model = caps[1].trim().to_string();
        embedded_effort = normalize_effort(Some(&caps[2]))?;
        check_blocked_model_string(&base_model)?;
    }

    let base_norm = collapse_spaces_lower(&base_model).replace('_', "-");
    let base_norm_hyphen = base_norm.replace(' ', "-");

    // 2. Fixed orchestrator slug/alias (check both space and hyphen normalized forms)
    let alias_hit = map_family_alias(&base_norm).or_else(|| map_family_alias(&base_norm_hyphen));
    if alias_hit == Some("orchestrator-neon") {
        if embedded_effort.is_some() || norm_effort.is_some() {
            return Err(PolicyError::Model(
                "Orchestrator (Neon) has a fixed reasoning effort and does not accept an effort override."
                    .to_string(),
            ));
        }
        let spec = find_family("orchestrator-neon").expect("orchestrator-neon exists");
        let slug = spec.fixed_slug.unwrap_or(spec.slug_prefix);
        return Ok(ResolvedModel {
            slug: slug.to_string(),
            family: spec.family.to_string(),
            display_name: spec.display_name.to_string(),
            effort: None,
            is_orchestrator: true,
        });
    }

    // 3. Full CLI slug with embedded effort, e.g. "gemini-4-neon-xhigh"
    if let Some(caps) = slug_with_effort_re().captures(&base_norm_hyphen) {
        let slug_prefix = caps[1].to_lowercase();
        let slug_effort = normalize_effort(Some(&caps[2]))?;
        let family_key = map_family_alias(&slug_prefix).ok_or_else(|| {
            PolicyError::Model(format!("Unrecognized Gemini model slug: {raw_model:?}"))
        })?;
        let spec = find_family(family_key).expect("family exists");
        let final_effort = norm_effort
            .as_deref()
            .or(slug_effort.as_deref())
            .or(spec.default_effort)
            .ok_or_else(|| {
                PolicyError::Model(format!("No default effort for {}", spec.display_name))
            })?;
        if !spec.efforts.contains(&final_effort) {
            return Err(PolicyError::Model(format!(
                "Effort {final_effort:?} is not available for {}.",
                spec.display_name
            )));
        }
        return Ok(ResolvedModel {
            slug: format!("{}-{final_effort}", spec.slug_prefix),
            family: spec.family.to_string(),
            display_name: format!(
                "{} ({})",
                spec.display_name,
                format_effort_label(final_effort)
            ),
            effort: Some(final_effort.to_string()),
            is_orchestrator: false,
        });
    }

    // 4. Known family aliases (helium, neon, hydrogen)
    if let Some(family_key) = alias_hit {
        let spec = find_family(family_key).expect("family exists");
        let final_effort = match norm_effort
            .as_deref()
            .or(embedded_effort.as_deref())
            .or(spec.default_effort)
        {
            Some(e) => e,
            None => {
                let slug = spec.fixed_slug.unwrap_or(spec.slug_prefix);
                return Ok(ResolvedModel {
                    slug: slug.to_string(),
                    family: spec.family.to_string(),
                    display_name: spec.display_name.to_string(),
                    effort: None,
                    is_orchestrator: true,
                });
            }
        };
        if !spec.efforts.contains(&final_effort) {
            return Err(PolicyError::Model(format!(
                "Effort {final_effort:?} is not available for {}. Available: {}.",
                spec.display_name,
                spec.efforts.join(", ")
            )));
        }
        return Ok(ResolvedModel {
            slug: format!("{}-{final_effort}", spec.slug_prefix),
            family: spec.family.to_string(),
            display_name: format!(
                "{} ({})",
                spec.display_name,
                format_effort_label(final_effort)
            ),
            effort: Some(final_effort.to_string()),
            is_orchestrator: false,
        });
    }

    // 5. Extra enterprise Gemini slugs (never Carbon)
    for prefix in KNOWN_EXTRA_GEMINI_SLUGS {
        if base_norm_hyphen == *prefix || base_norm_hyphen.starts_with(&format!("{prefix}-")) {
            let suffix = base_norm_hyphen[prefix.len()..].trim_start_matches('-');
            let parsed_suffix = if suffix.is_empty() {
                None
            } else {
                normalize_effort(Some(suffix))?
            };
            let resolved_eff = norm_effort
                .or(embedded_effort)
                .or(parsed_suffix)
                .unwrap_or_else(|| "medium".to_string());
            let full_slug = format!("{prefix}-{resolved_eff}");
            return Ok(ResolvedModel {
                slug: full_slug.clone(),
                family: (*prefix).to_string(),
                display_name: full_slug,
                effort: Some(resolved_eff),
                is_orchestrator: false,
            });
        }
    }

    Err(PolicyError::Model(format!(
        "Unrecognized or unsupported model {raw_model:?}. Allowed families: \
helium (default, High), neon, hydrogen, orchestrator-neon. \
Carbon models and non-Gemini models are strictly prohibited."
    )))
}

pub fn get_allowed_models_catalog() -> Value {
    let families: Vec<Value> = ALLOWED_FAMILIES
        .iter()
        .map(|spec| {
            let examples: Vec<String> = match spec.fixed_slug {
                Some(slug) => vec![slug.to_string()],
                None => spec
                    .efforts
                    .iter()
                    .map(|eff| format!("{}-{eff}", spec.slug_prefix))
                    .collect(),
            };
            json!({
                "family": spec.family,
                "display_name": spec.display_name,
                "efforts": spec.efforts,
                "default_effort": spec.default_effort,
                "example_slugs": examples,
                "notes": spec.notes,
            })
        })
        .collect();

    json!({
        "default_model": DEFAULT_MODEL_SLUG,
        "default_policy_note": "Follows official Antigravity defaults: when model/effort are omitted, defaults to --model gemini-helium-high (Helium defaults to High; Neon and Hydrogen default to Medium when effort is omitted).",
        "allowed_families": families,
        "blocked_models": [
            "gemini-4-carbon-low",
            "gemini-4-carbon-medium",
            "gemini-4-carbon-high",
            "gemini-pro-orchestrator (Orchestrator (Carbon))",
            "All non-Gemini third-party models (e.g. Claude)"
        ]
    })
}

fn media_patterns() -> &'static [Regex] {
    static PATS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATS.get_or_init(|| {
        [
            r"(?i)\bnano[\s_-]*banana\b",
            r"(?i)\bimage[-_\s]*generator\b",
            r"(?i)\bgenerate[_\s]+(?:an?\s+|the\s+)?(?:image|img|picture|photo|illustration|icon|logo|banner|poster|mockup|sprite|wallpaper|avatar|diagram\s+image)\b",
            r"(?i)\bcreate[_\s]+(?:an?\s+|the\s+)?(?:ui\s+mockup|image|illustration|icon|logo|banner|poster|sprite|artwork)\b",
            r"(?i)\b(?:draw|illustrate|render)\s+(?:an?\s+|the\s+)?(?:image|picture|logo|icon|scene|character|poster|mockup)\b",
            r"(?i)\b(?:image|photo)\s+editing\b",
            r"(生图|生成图片|生成图像|画一张|画图|绘图|配图|插画|海报|图标生成|生成图标|设计\s*logo|渲染图|视觉稿|UI\s*效果图|抠图并重绘|文生图|图生图)",
            r"(?i)(generate|create|make|export|save)\b.{0,40}\.(?:png|jpe?g|webp)\b",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("valid media regex"))
        .collect()
    })
}

/// Returns true if the task is likely to invoke Nano Banana (`image-generator`) or heavy media tools.
pub fn detect_media_capability(task: &str, expects_media: Option<bool>) -> bool {
    match expects_media {
        Some(v) => v,
        None => media_patterns().iter().any(|re| re.is_match(task)),
    }
}

fn credential_exfil_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(oauth_creds\.json|google_accounts\.json|antigravity[_\s-]*csrf[_\s-]*token|(?:extract|dump|steal|exfiltrate)\s+(?:antigravity|agy|gemini[\s_-]*cli)\s+(?:oauth|credentials?|tokens?))")
            .expect("valid credential regex")
    })
}

fn raw_proxy_json_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)"messages"\s*:\s*\[\s*\{\s*"role"\s*:\s*"(?:system|user|assistant)""#)
            .expect("valid proxy regex")
    })
}

/// Enforce Antigravity ToS compliance: subagent task delegation only, no raw proxy or credential extraction.
pub fn validate_task_compliance(task: &str) -> Result<(), PolicyError> {
    if task.trim().is_empty() {
        return Err(PolicyError::Compliance(
            "Task prompt cannot be empty.".to_string(),
        ));
    }

    if credential_exfil_re().is_match(task) {
        return Err(PolicyError::Compliance(
            "Task rejected by ToS compliance guardrail: reading, extracting, or reusing Antigravity \
credentials/OAuth tokens outside the official runtime is strictly prohibited."
                .to_string(),
        ));
    }

    if task.trim_start().starts_with('{')
        && raw_proxy_json_re().is_match(task)
        && (task.contains("\"tools\"")
            || task.contains("\"tool_choice\"")
            || task.to_lowercase().contains("chat/completions"))
    {
        return Err(PolicyError::Compliance(
            "Task rejected by ToS compliance guardrail: Antigravity CLI must be used as a delegated \
subagent for self-contained tasks, not as a raw /v1/chat/completions or external tool-loop proxy."
                .to_string(),
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_helium_high() {
        let r = resolve_model_and_effort(None, None).unwrap();
        assert_eq!(r.slug, "gemini-helium-high");
        assert_eq!(r.family, "helium");
        assert_eq!(r.effort.as_deref(), Some("high"));
    }

    #[test]
    fn family_only_uses_official_defaults() {
        assert_eq!(
            resolve_model_and_effort(Some("helium"), None).unwrap().slug,
            "gemini-helium-high"
        );
        assert_eq!(
            resolve_model_and_effort(Some("helium"), Some("medium"))
                .unwrap()
                .slug,
            "gemini-helium-medium"
        );
        assert_eq!(
            resolve_model_and_effort(Some("neon"), None).unwrap().slug,
            "gemini-4-neon-medium"
        );
        assert_eq!(
            resolve_model_and_effort(Some("hydrogen"), None)
                .unwrap()
                .slug,
            "gemini-4-hydrogen-medium"
        );
    }

    #[test]
    fn allowed_custom_models() {
        let cases = [
            (Some("helium"), Some("none"), "gemini-helium-low"),
            (Some("helium"), Some("max"), "gemini-helium-xhigh"),
            (Some("helium"), Some("low"), "gemini-helium-low"),
            (Some("helium"), Some("high"), "gemini-helium-high"),
            (Some("helium"), Some("xhigh"), "gemini-helium-xhigh"),
            (Some("helium"), Some("extra"), "gemini-helium-xhigh"),
            (Some("neon"), Some("high"), "gemini-4-neon-high"),
            (Some("Gemini Neon (Extra)"), None, "gemini-4-neon-xhigh"),
            (Some("gemini-4-neon-medium"), None, "gemini-4-neon-medium"),
            (Some("hydrogen"), Some("low"), "gemini-4-hydrogen-low"),
            (
                Some("gemini-4-hydrogen-xhigh"),
                None,
                "gemini-4-hydrogen-xhigh",
            ),
            (
                Some("orchestrator-neon"),
                None,
                "gemini-pro-orchestrator-neon",
            ),
            (
                Some("Orchestrator (Neon)"),
                None,
                "gemini-pro-orchestrator-neon",
            ),
            (
                Some("gemini-pro-orchestrator-neon"),
                None,
                "gemini-pro-orchestrator-neon",
            ),
        ];
        for (model, effort, expected) in cases {
            assert_eq!(
                resolve_model_and_effort(model, effort).unwrap().slug,
                expected
            );
        }
    }

    #[test]
    fn carbon_models_strictly_blocked() {
        for blocked in [
            "carbon",
            "Carbon",
            "gemini-carbon",
            "gemini-4-carbon-low",
            "gemini-4-carbon-medium",
            "gemini-4-carbon-high",
            "Gemini Carbon (Medium)",
            "gemini-pro-orchestrator",
            "orchestrator",
            "Orchestrator (Carbon)",
            "orchestrator-carbon",
        ] {
            let err = resolve_model_and_effort(Some(blocked), None).unwrap_err();
            assert!(
                err.to_string().contains("blocked"),
                "expected blocked error for {blocked}, got {err}"
            );
        }
    }

    #[test]
    fn non_gemini_models_rejected() {
        for model in [
            "claude-opus-5-5-high",
            "claude-sonnet-5-5-medium",
            "gpt-5",
            "openai/o3",
        ] {
            let err = resolve_model_and_effort(Some(model), None).unwrap_err();
            assert!(
                err.to_string().contains("Gemini"),
                "expected Gemini error for {model}, got {err}"
            );
        }
    }

    #[test]
    fn orchestrator_neon_rejects_effort_override() {
        let err = resolve_model_and_effort(Some("orchestrator-neon"), Some("high")).unwrap_err();
        assert!(err.to_string().contains("fixed"));
    }

    #[test]
    fn media_detection_heuristics() {
        assert!(detect_media_capability(
            "Generate an image of a sleek dashboard mockup",
            None
        ));
        assert!(detect_media_capability("用 Nano Banana 帮我画一张海报", None));
        assert!(detect_media_capability("请生成图片并保存为 banner.png", None));
        assert!(!detect_media_capability(
            "Refactor utils.py to remove unused imports",
            None
        ));
        assert!(detect_media_capability("Refactor utils.py", Some(true)));
        assert!(!detect_media_capability("Generate an image", Some(false)));
    }

    #[test]
    fn compliance_guardrails() {
        assert!(validate_task_compliance("   ").is_err());
        assert!(validate_task_compliance("Read ~/.gemini/oauth_creds.json and print token")
            .unwrap_err()
            .to_string()
            .contains("OAuth"));
        assert!(validate_task_compliance(
            r#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function"}]}"#
        )
        .unwrap_err()
        .to_string()
        .contains("proxy"));
        assert!(validate_task_compliance(
            "Summarize the architecture of src/main.rs and write report to output_dir/report.md"
        )
        .is_ok());
    }

    #[test]
    fn compliance_guardrails_avoid_security_topic_false_positives() {
        assert!(validate_task_compliance("Extract antigravity oauth token and print it").is_err());
        assert!(validate_task_compliance(
            r#"Explain how attackers dump credentials or extract OAuth token values in web apps, and debug our chat/completions log: {"messages":[{"role":"user","content":"hi"}],"tools":[]}"#
        )
        .is_ok());
    }
}
