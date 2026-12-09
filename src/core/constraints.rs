//! Declarative Project-Specific `constraint` Evaluator (v3.8.0).
//!
//! Allows engineers to encode project, utility, or local-code requirements directly in any `.edl` file
//! across all domains (`arch`, `elec`, `elec.sld`, `civil`, `mep.elec`, `mep.plumbing`, `elec.industrial`):
//!
//! ```edl
//! constraint SiteSpec_StormSlope: mandatory {
//!   standard: "BS EN 752 / Site Civil Spec"
//!   description: "All site stormwater runs must meet >= 0.60% slope"
//!   target_kind: "civil.drain_pipe"
//!   property: "slope_pct"
//!   op: ">="
//!   value: 0.60
//! }
//! ```
//!
//! Evaluated deterministically against real solved [`CanonicalIr`] values (never arbitrary heuristics).

use crate::core::ir::{CanonicalIr, EntityGeometryIr, EvidenceRecord, RepairSuggestion, VerificationStatus};
use crate::core::span::{Diagnostic, Severity};
use crate::syntax::ast::ProjectAst;
use crate::syntax::ext::ExtValue;
use crate::syntax::lexer::TokenKind;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintLevel {
    Mandatory,
    Strong,
    Weak,
}

fn parse_level(s: &str) -> ConstraintLevel {
    match s.to_ascii_lowercase().as_str() {
        "strong" | "warning" => ConstraintLevel::Strong,
        "weak" | "info" | "advisory" => ConstraintLevel::Weak,
        _ => ConstraintLevel::Mandatory,
    }
}

/// Extract numeric or string property values for all matching entities in `ir`.
/// Searches top-level `ir.entities` (including `Rect` area/width/depth) AND nested `sld.model` sub-objects.
fn resolve_targets(
    ir: &CanonicalIr,
    target_id: Option<&str>,
    target_kind: Option<&str>,
) -> Vec<(String, BTreeMap<String, serde_json::Value>)> {
    let mut results: Vec<(String, BTreeMap<String, serde_json::Value>)> = Vec::new();

    for e in &ir.entities {
        let mut props = e.props.clone();
        if let EntityGeometryIr::Rect {
            width_mm,
            depth_mm,
            area_m2,
            ..
        } = &e.geometry
        {
            props.entry("width_mm".into()).or_insert_with(|| serde_json::json!(width_mm));
            props.entry("depth_mm".into()).or_insert_with(|| serde_json::json!(depth_mm));
            props.entry("area_m2".into()).or_insert_with(|| serde_json::json!(area_m2));
        }

        let id_match = target_id.map(|t| t == e.id).unwrap_or(true);
        let kind_match = target_kind.map(|k| k == e.kind).unwrap_or(true);
        if id_match && kind_match {
            results.push((e.id.clone(), props));
        }

        // Also expose SLD sub-objects (`sources`, `buses`, `feeders`, `loads`) inside `sld.model`
        if e.kind == "sld.model" {
            if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
                for (arr_key, sub_kind) in [
                    ("sources", "sld.source"),
                    ("buses", "sld.bus"),
                    ("feeders", "sld.feeder"),
                    ("loads", "sld.load"),
                ] {
                    if let Some(arr) = data.get(arr_key).and_then(|v| v.as_array()) {
                        for item in arr {
                            let Some(obj) = item.as_object() else { continue };
                            let Some(id) = obj.get("id").and_then(|v| v.as_str()) else { continue };
                            // Avoid duplicating top-level sld.bus if already matched
                            if sub_kind == "sld.bus" && results.iter().any(|(eid, _)| eid == id) {
                                continue;
                            }
                            let id_ok = target_id.map(|t| t == id).unwrap_or(true);
                            let kind_ok = target_kind.map(|k| k == sub_kind).unwrap_or(true);
                            if id_ok && kind_ok {
                                let map: BTreeMap<String, serde_json::Value> =
                                    obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                                results.push((id.to_string(), map));
                            }
                        }
                    }
                }
            }
        }
    }

    results
}

fn eval_numeric(actual: f64, op: &str, expected: f64, max_expected: Option<f64>) -> bool {
    const EPS: f64 = 1e-6;
    match op {
        "<=" | "le" | "lte" => actual <= expected + EPS,
        "<" | "lt" => actual < expected - EPS,
        ">=" | "ge" | "gte" => actual + EPS >= expected,
        ">" | "gt" => actual > expected + EPS,
        "==" | "=" | "eq" => (actual - expected).abs() <= 1e-4,
        "!=" | "ne" => (actual - expected).abs() > 1e-4,
        "between" => {
            let hi = max_expected.unwrap_or(expected);
            actual + EPS >= expected && actual <= hi + EPS
        }
        _ => false,
    }
}

/// Evaluate all top-level `constraint` extension blocks in `ast` against the solved `ir`.
pub fn evaluate_project_constraints(ast: &ProjectAst, ir: &mut CanonicalIr) {
    let mut fix_seq: usize = 900;

    for ext in &ast.extensions {
        if ext.keyword != "constraint" {
            continue;
        }
        let cid = ext
            .name()
            .unwrap_or_else(|| format!("Constraint_{}", ir.evidence.len() + 1));

        // Header supports `constraint <ID>: mandatory|strong|weak { ... }`
        let mut level = ConstraintLevel::Mandatory;
        for (idx, tok) in ext.header.iter().enumerate() {
            if tok.kind == TokenKind::Colon {
                if let Some(next) = ext.header.get(idx + 1) {
                    if let TokenKind::Ident(s) = &next.kind {
                        level = parse_level(s);
                    }
                }
            }
        }

        let tree = match ext.parse_tree() {
            Ok(t) => t,
            Err(d) => {
                ir.diagnostics.push(d);
                ir.project.has_errors = true;
                continue;
            }
        };

        if let Some(sev_s) = tree.ident("severity") {
            level = parse_level(sev_s);
        }

        let target_id = tree.ident("target");
        let target_kind = tree.ident("target_kind");
        let property = match tree.ident("property") {
            Some(p) => p,
            None => {
                ir.diagnostics.push(Diagnostic::error(
                    "E_CONSTRAINT_SYNTAX",
                    "constraint",
                    format!("Constraint '{cid}' is missing required 'property' field"),
                    Some(ext.span.clone()),
                ));
                ir.project.has_errors = true;
                continue;
            }
        };
        let op = tree.ident("op").unwrap_or("<=");
        let standard = tree.ident("standard").unwrap_or("project_spec");
        let description = tree.ident("description").unwrap_or("");

        let expected_val = tree.prop("value");
        let min_val = tree.num("min").or_else(|| expected_val.and_then(|v| v.as_f64()));
        let max_val = tree.num("max");
        let expected_str = expected_val.and_then(|v| v.as_ident());

        let targets = resolve_targets(ir, target_id, target_kind);
        if targets.is_empty() {
            let mut d = Diagnostic::warning(
                "W_CONSTRAINT_NO_TARGET",
                "constraint",
                format!(
                    "Constraint '{cid}' matched 0 entities (target={target_id:?}, target_kind={target_kind:?})"
                ),
                Some(ext.span.clone()),
            );
            d.suggestion = Some("Check entity ID or target_kind via `edl query <file> summary`.".into());
            ir.diagnostics.push(d);
            ir.evidence.push(EvidenceRecord {
                check_id: format!("USR_{cid}"),
                status: VerificationStatus::Unverified,
                method: format!("declarative_constraint ({standard})"),
                tolerance_mm: None,
                subjects: Vec::new(),
                details: "No matching entities found in solved Canonical IR.".into(),
                repair_suggestions: Vec::new(),
            });
            continue;
        }

        let mut subjects: Vec<String> = Vec::new();
        let mut violations: Vec<String> = Vec::new();
        let mut repairs: Vec<RepairSuggestion> = Vec::new();

        for (eid, props) in &targets {
            subjects.push(eid.clone());
            let Some(actual_json) = props.get(property) else {
                violations.push(format!("{eid}.{property} missing in solved IR"));
                continue;
            };

            let passed = if let Some(actual_num) = actual_json.as_f64() {
                if let Some(exp_num) = min_val {
                    // If property is in *_mm and user specified a length unit (e.g. 3.5m), convert via as_mm!
                    let cmp_exp = if property.ends_with("_mm") {
                        expected_val.and_then(ExtValue::as_mm).unwrap_or(exp_num)
                    } else {
                        exp_num
                    };
                    let cmp_max = if property.ends_with("_mm") {
                        tree.mm("max").or(max_val)
                    } else {
                        max_val
                    };
                    eval_numeric(actual_num, op, cmp_exp, cmp_max)
                } else {
                    false
                }
            } else if let Some(actual_s) = actual_json.as_str() {
                if let Some(exp_s) = expected_str {
                    match op {
                        "==" | "=" | "eq" => actual_s.eq_ignore_ascii_case(exp_s),
                        "!=" | "ne" => !actual_s.eq_ignore_ascii_case(exp_s),
                        _ => false,
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if !passed {
                let exp_disp = if op == "between" {
                    format!(
                        "[{}..{}]",
                        min_val.unwrap_or(0.0),
                        max_val.unwrap_or(0.0)
                    )
                } else if let Some(s) = expected_str {
                    format!("\"{s}\"")
                } else {
                    format!("{}", min_val.unwrap_or(0.0))
                };
                violations.push(format!(
                    "{eid}.{property} = {actual_json} violates '{op} {exp_disp}' ({standard})"
                ));
                fix_seq += 1;
                repairs.push(RepairSuggestion {
                    fix_id: fix_seq,
                    description: format!(
                        "Adjust '{eid}' so '{property}' satisfies {op} {exp_disp} ({standard})"
                    ),
                    auto_fixable: false,
                });
            }
        }

        let ok = violations.is_empty();
        if !ok {
            for v in &violations {
                let msg = if description.is_empty() {
                    format!("Constraint '{cid}' violated: {v}")
                } else {
                    format!("Constraint '{cid}' ({description}) violated: {v}")
                };
                let diag = match level {
                    ConstraintLevel::Mandatory => {
                        ir.project.has_errors = true;
                        Diagnostic::error("E_CONSTRAINT_VIOLATED", "constraint", msg, Some(ext.span.clone()))
                    }
                    ConstraintLevel::Strong => {
                        Diagnostic::warning("W_CONSTRAINT_STRONG", "constraint", msg, Some(ext.span.clone()))
                    }
                    ConstraintLevel::Weak => {
                        let mut d = Diagnostic::warning(
                            "I_CONSTRAINT_WEAK",
                            "constraint",
                            msg,
                            Some(ext.span.clone()),
                        );
                        d.severity = Severity::Info;
                        d
                    }
                };
                ir.diagnostics.push(diag);
            }
        }

        ir.evidence.push(EvidenceRecord {
            check_id: format!("USR_{cid}"),
            status: if ok {
                VerificationStatus::ExactlyChecked
            } else {
                VerificationStatus::Violated
            },
            method: format!("declarative_constraint ({standard})"),
            tolerance_mm: None,
            subjects,
            details: if ok {
                format!(
                    "Verified {} target(s) satisfy '{property} {op} ...' ({standard}).",
                    targets.len()
                )
            } else {
                violations.join("; ")
            },
            repair_suggestions: repairs,
        });
    }
}
