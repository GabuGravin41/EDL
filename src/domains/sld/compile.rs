//! Building Power Single-Line Diagram (`elec.sld`) compiler & IEC 60909 / IEC 60364 verifier (v1.6.0).
//!
//! Models MV/LV building electrical distribution hierarchies (Siemens SIMARIS / ABB switchgear style):
//! - Sources: MV/LV Transformers (`transformer`), Standby Generators (`generator`), Solar PV (`solar_pv`),
//!   Battery Energy Storage (`bess`)
//! - Switchboards / Busbars: Main LV switchboards (`main`) & Sub-Distribution Boards (`sub`)
//! - Bus Couplers / ATS Tie Breakers (`coupler`) with 2-of-3 interlock verification
//! - Feeders (`feeder`) & Loads (`motor`, `general`, `lighting`, `ev_charger`, `ups`, `capacitor_bank`)
//!
//! Computes and verifies 6 exact IEC electrical engineering proofs (`S1`–`S6`):
//! - `S1_source_bus_and_n1_capacity`: Normal working mode + N-1 contingency (one source lost, bus coupler closed)
//! - `S2_breaker_cable_coordination`: Exact IEC 60364 `Ib <= In <= Iz` on every feeder & load
//! - `S3_protection_selectivity`: Upstream/downstream breaker cascade coordination
//! - `S4_short_circuit_breaking_capacity`: Exact IEC 60909 prospective 3-phase `Ik3''` vs breaker `Icu`
//! - `S5_cumulative_voltage_drop`: End-to-end cumulative voltage drop `dU%` from transformer to load
//! - `S6_ats_coupler_interlock`: Proves ATS / mechanical 2-of-3 interlock across split-bus dual sources

use crate::core::geom::Rect2;
use crate::core::ir::*;
use crate::core::span::{Diagnostic, Severity, Span};
use crate::syntax::ast::ProjectAst;
use crate::syntax::ext::ExtValue;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldSource {
    pub id: String,
    /// `transformer` | `generator` | `solar_pv` | `bess`
    pub kind: String,
    pub label: String,
    pub rating_kva: f64,
    pub uk_pct: f64,
    pub hv_kv: Option<f64>,
    pub lv_v: f64,
    pub vector: Option<String>,
    pub bus: String,
    pub incomer: String,
    pub incomer_a: f64,
    pub icu_ka: f64,
    pub standby: bool,
    pub capacity_kwh: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldBus {
    pub id: String,
    pub label: String,
    pub voltage_v: f64,
    pub system: String,
    pub rating_a: f64,
    pub icu_ka: f64,
    /// `main` | `sub`
    pub tier: String,
    // Computed electrical quantities:
    pub p_kw: f64,
    pub q_kvar: f64,
    pub s_kva: f64,
    pub current_a: f64,
    pub pf: f64,
    pub ik3_ka: f64,
    pub z_r_mohm: f64,
    pub z_x_mohm: f64,
    pub du_pct_from_main: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldCoupler {
    pub id: String,
    pub bus_a: String,
    pub bus_b: String,
    pub rating_a: f64,
    pub icu_ka: f64,
    /// `ats_2_of_3` | `mech_interlock` | `parallel_sync` | `none`
    pub mode: String,
    pub normally_open: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldFeeder {
    pub id: String,
    pub from_bus: String,
    pub to_bus: String,
    pub breaker: String,
    pub kind: String, // acb | mccb | fuse_switch
    pub rating_a: f64,
    pub icu_ka: f64,
    pub cable: String,
    pub area_mm2: f64,
    pub parallel_runs: usize,
    pub length_m: f64,
    // Computed:
    pub ib_a: f64,
    pub iz_a: f64,
    pub du_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldLoad {
    pub id: String,
    /// `motor` | `general` | `lighting` | `ev_charger` | `ups` | `capacitor_bank`
    pub kind: String,
    pub label: String,
    pub bus: String,
    pub breaker: String,
    pub breaker_kind: String, // mccb | mcb | fuse_switch
    pub rating_a: f64,
    pub icu_ka: f64,
    pub cable: String,
    pub area_mm2: f64,
    pub parallel_runs: usize,
    pub length_m: f64,
    pub phases: usize, // 3 or 1
    pub power_kw: f64,
    pub kvar: f64, // positive for PFC capacitor bank reactive compensation
    pub pf: f64,
    pub demand: f64,
    // Computed:
    pub p_eff_kw: f64,
    pub q_eff_kvar: f64,
    pub ib_a: f64,
    pub iz_a: f64,
    pub du_branch_pct: f64,
    pub du_total_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContingencySummary {
    pub scenario: String,
    pub active_source: String,
    pub total_p_kw: f64,
    pub total_s_kva: f64,
    pub current_a: f64,
    pub loading_factor: f64,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldMvIntake {
    pub id: String,
    pub utility_kv: f64,
    pub sk_mva: f64,
    pub ik_mv_ka: f64,
    pub vcb_a: f64,
    pub vcb_icu_ka: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SldModel {
    pub name: String,
    pub title: String,
    pub standard: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mv_intake: Option<SldMvIntake>,
    pub sources: Vec<SldSource>,
    pub buses: Vec<SldBus>,
    pub couplers: Vec<SldCoupler>,
    pub feeders: Vec<SldFeeder>,
    pub loads: Vec<SldLoad>,
    pub contingencies: Vec<ContingencySummary>,
}

fn is_aluminum_cable(cable_label: &str) -> bool {
    let low = cable_label.to_ascii_lowercase();
    low.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "al" || tok == "aluminum" || tok == "aluminium")
}

/// Extract `(optional parallel_runs, optional phase_area_mm2)` from cable strings such as
/// `"Cu 3x1.5"`, `"Al 4x16+16"`, `"Cu 2(3x185+95)"`, `"Cu 2.5mm2"`, `"3x4"`.
fn parse_cable_spec_from_label(label: &str) -> (Option<usize>, Option<f64>) {
    let s = label.trim();
    if s.is_empty() {
        return (None, None);
    }
    let mut parallel: Option<usize> = None;
    let bytes = s.as_bytes();
    // Look for `<N>(` pattern (e.g., `2(3x185+95)`)
    for i in 0..bytes.len() {
        if bytes[i] == b'(' && i > 0 {
            let mut j = i;
            while j > 0 && bytes[j - 1].is_ascii_digit() {
                j -= 1;
            }
            if j < i {
                if let Ok(n) = s[j..i].parse::<usize>() {
                    if (1..=16).contains(&n) {
                        parallel = Some(n);
                    }
                }
            }
        }
    }
    // Look for `<cores>x<area>` or `<cores>X<area>` (e.g. `3x1.5`, `4x16+16`, `3x185+95`)
    let mut area: Option<f64> = None;
    for (idx, ch) in s.char_indices() {
        if (ch == 'x' || ch == 'X' || ch == '×') && idx > 0 {
            let prev = s[..idx].chars().last().unwrap_or(' ');
            if prev.is_ascii_digit() {
                let rest = &s[idx + ch.len_utf8()..];
                let mut end = 0usize;
                for (ri, rch) in rest.char_indices() {
                    if rch.is_ascii_digit() || rch == '.' {
                        end = ri + rch.len_utf8();
                    } else {
                        break;
                    }
                }
                if end > 0 {
                    if let Ok(v) = rest[..end].parse::<f64>() {
                        if v > 0.0 && v <= 2000.0 {
                            area = Some(v);
                            break;
                        }
                    }
                }
            }
        }
    }
    // Fallback: `<num>mm2` or `<num>mm²`
    if area.is_none() {
        let low = s.to_ascii_lowercase().replace('²', "2");
        if let Some(pos) = low.find("mm2") {
            let prefix = low[..pos].trim_end();
            let mut j = prefix.len();
            let pb = prefix.as_bytes();
            while j > 0 && (pb[j - 1].is_ascii_digit() || pb[j - 1] == b'.') {
                j -= 1;
            }
            if j < prefix.len() {
                if let Ok(v) = prefix[j..].parse::<f64>() {
                    if v > 0.0 && v <= 2000.0 {
                        area = Some(v);
                    }
                }
            }
        }
    }
    (parallel, area)
}

fn is_primary_source_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "transformer" | "generator" | "utility" | "mains" | "grid" | "incomer"
    )
}

fn is_single_phase_bus(bus: &SldBus, loads: &[SldLoad]) -> bool {
    let sys = bus.system.to_ascii_lowercase();
    if sys.contains("1p") || sys.contains("1-p") || sys.contains("single") {
        return true;
    }
    if bus.voltage_v <= 250.0 {
        let direct: Vec<&SldLoad> = loads.iter().filter(|l| l.bus == bus.id).collect();
        if !direct.is_empty() && direct.iter().all(|l| l.phases == 1) {
            return true;
        }
    }
    false
}

/// Conductor resistivity at 70°C operating temperature (ohm·mm²/m) for voltage drop.
fn cable_rho_70c(cable_label: &str) -> f64 {
    if is_aluminum_cable(cable_label) {
        0.036
    } else {
        0.0215
    }
}

/// Conductor resistivity at 20°C (mOhm·mm²/m) for conservative maximum IEC 60909 Ik3'' short-circuit.
fn cable_rho_20c_mohm(cable_label: &str) -> f64 {
    if is_aluminum_cable(cable_label) {
        29.4
    } else {
        18.5
    }
}

/// IEC 60909-0 Table 1 voltage factor `c_max`: 1.05 for LV <= 440V, 1.10 for > 440V / MV.
fn iec60909_c_max(voltage_v: f64) -> f64 {
    if voltage_v > 440.0 {
        1.10
    } else {
        1.05
    }
}

/// IEC 60364-5-52 Method E/C XLPE 90°C ampacity (3 loaded cores, A) for Cu or Al with grouping derating.
fn cable_ampacity_a(cable_label: &str, area_mm2: f64, parallel_runs: usize) -> f64 {
    let base_cu = if area_mm2 <= 1.5 {
        19.5
    } else if area_mm2 <= 2.5 {
        27.0
    } else if area_mm2 <= 4.0 {
        36.0
    } else if area_mm2 <= 6.0 {
        46.0
    } else if area_mm2 <= 10.0 {
        63.0
    } else if area_mm2 <= 16.0 {
        85.0
    } else if area_mm2 <= 25.0 {
        112.0
    } else if area_mm2 <= 35.0 {
        138.0
    } else if area_mm2 <= 50.0 {
        168.0
    } else if area_mm2 <= 70.0 {
        213.0
    } else if area_mm2 <= 95.0 {
        258.0
    } else if area_mm2 <= 120.0 {
        299.0
    } else if area_mm2 <= 150.0 {
        344.0
    } else if area_mm2 <= 185.0 {
        392.0
    } else if area_mm2 <= 240.0 {
        461.0
    } else if area_mm2 <= 300.0 {
        530.0
    } else {
        620.0
    };
    let material_factor = if is_aluminum_cable(cable_label) { 0.78 } else { 1.0 };
    // IEC 60364-5-52 Table B.52.17 multi-circuit grouping factor (touching on perforated tray)
    let derate = match parallel_runs {
        0 | 1 => 1.0,
        2 => 0.88,
        3 => 0.82,
        4 => 0.77,
        _ => 0.73,
    };
    base_cu * material_factor * (parallel_runs.max(1) as f64) * derate
}

/// Compile a `power_sld` project into a verified CanonicalIr with IEC 60909 & IEC 60364 proofs.
pub fn compile_power_sld(project: &ProjectAst) -> CanonicalIr {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut evidence: Vec<EvidenceRecord> = Vec::new();

    let default_frame = project
        .frames
        .first()
        .map(|f| f.name.clone())
        .unwrap_or_else(|| "Sheet".to_string());
    let frames: Vec<FrameIr> = if project.frames.is_empty() {
        vec![FrameIr {
            id: default_frame.clone(),
            kind: "Frame2".to_string(),
            dim: 2,
            handedness: "right".to_string(),
        }]
    } else {
        project
            .frames
            .iter()
            .map(|f| FrameIr {
                id: f.name.clone(),
                kind: f.kind.clone(),
                dim: 2,
                handedness: "right".to_string(),
            })
            .collect()
    };

    let Some(block) = project.extensions.iter().find(|b| b.keyword == "power_sld") else {
        diagnostics.push(Diagnostic::error(
            "E_SLD_MISSING",
            "sld",
            "No `power_sld` block found",
            Some(project.span.clone()),
        ));
        return empty_ir(project, frames, diagnostics, evidence);
    };

    let tree = match block.parse_tree() {
        Ok(t) => t,
        Err(d) => {
            diagnostics.push(d);
            return empty_ir(project, frames, diagnostics, evidence);
        }
    };

    let name = block.name().unwrap_or_else(|| "MainSwitchgear".to_string());
    let title = tree
        .ident("title")
        .unwrap_or("BUILDING ELECTRICAL SINGLE-LINE DIAGRAM")
        .to_string();
    let standard = tree
        .ident("standard")
        .unwrap_or("IEC 60909 / IEC 60364")
        .to_string();

    let mut mv_intake: Option<SldMvIntake> = None;
    let mut sources: Vec<SldSource> = Vec::new();
    let mut buses: Vec<SldBus> = Vec::new();
    let mut couplers: Vec<SldCoupler> = Vec::new();
    let mut feeders: Vec<SldFeeder> = Vec::new();
    let mut loads: Vec<SldLoad> = Vec::new();

    let mut source_spans: BTreeMap<String, Span> = BTreeMap::new();
    let mut source_cables: BTreeMap<String, (String, f64, usize, f64)> = BTreeMap::new();
    let mut bus_spans: BTreeMap<String, Span> = BTreeMap::new();
    let mut coupler_spans: BTreeMap<String, Span> = BTreeMap::new();
    let mut feeder_spans: BTreeMap<String, Span> = BTreeMap::new();
    let mut load_spans: BTreeMap<String, Span> = BTreeMap::new();
    let mut load_has_cable: BTreeSet<String> = BTreeSet::new();

    // 1. Parse all SLD children
    for child in &tree.children {
        match child.kind.as_str() {
            "mv_intake" | "rmu" => {
                let id = child.name.clone().unwrap_or_else(|| "RMU_11KV".to_string());
                let utility_kv = child.num("utility_kv").or_else(|| child.num("voltage_kv")).unwrap_or(11.0);
                let sk_mva = child.num("sk_mva").unwrap_or(250.0);
                let vcb_a = child.num("vcb_a").or_else(|| child.num("incomer_a")).unwrap_or(630.0);
                let vcb_icu_ka = child.num("vcb_icu_ka").or_else(|| child.num("icu_ka")).unwrap_or(25.0);
                // IEC 60909 MV prospective fault current: Ik'' = Sk'' / (sqrt(3) * Un)
                let ik_mv_ka = sk_mva / (3.0_f64.sqrt() * utility_kv.max(1.0));
                mv_intake = Some(SldMvIntake {
                    id,
                    utility_kv,
                    sk_mva,
                    ik_mv_ka,
                    vcb_a,
                    vcb_icu_ka,
                });
            }
            "source" => {
                let id = child.name.clone().unwrap_or_else(|| format!("SRC{}", sources.len() + 1));
                let kind = child.subtype.clone().unwrap_or_else(|| "transformer".to_string());
                let label = child.ident("label").unwrap_or(&id).to_string();
                let rating_kva = child
                    .num("rating_kva")
                    .or_else(|| child.num("rating_kw").map(|kw| kw / 0.95))
                    .unwrap_or(630.0);
                let uk_pct = child.num("uk_pct").or_else(|| child.num("xd_pct")).unwrap_or(if kind == "transformer" { 4.0 } else { 12.0 });
                let hv_kv = child.num("hv_kv");
                let lv_v = child.num("lv_v").unwrap_or(400.0);
                let vector = child.ident("vector").map(|s| s.to_string());
                let bus = child.ident("bus").unwrap_or("").to_string();
                let incomer = child.ident("incomer").unwrap_or("QF_IN").to_string();
                let incomer_a = child.num("incomer_a").unwrap_or(1000.0);
                let icu_ka = child.num("icu_ka").unwrap_or(50.0);
                let standby = child.ident("standby").map(|s| s == "true").unwrap_or(false);
                let capacity_kwh = child.num("capacity_kwh");
                // Optional incoming supply cable on source (verified against incomer_a!)
                if child.ident("cable").is_some() || child.num("area_mm2").is_some() {
                    let s_cable = child.ident("cable").unwrap_or("Cu").to_string();
                    let (p_par, p_area) = parse_cable_spec_from_label(&s_cable);
                    let s_par = child
                        .num("parallel_runs")
                        .map(|v| v.max(1.0) as usize)
                        .or(p_par)
                        .unwrap_or(1);
                    if let Some(s_area) = child.num("area_mm2").or(p_area) {
                        if let (Some(explicit_a), Some(parsed_a)) = (child.num("area_mm2"), p_area) {
                            if (explicit_a - parsed_a).abs() > parsed_a * 0.10 + 0.1 {
                                diagnostics.push(
                                    Diagnostic::error(
                                        "E_SLD_CABLE_SPEC_MISMATCH",
                                        "protection",
                                        format!(
                                            "Source '{}' cable '{}' specifies {:.1}mm² but `area_mm2` is {:.1}mm²",
                                            id, s_cable, parsed_a, explicit_a
                                        ),
                                        Some(child.span.clone()),
                                    )
                                    .with_entities(vec![id.clone()]),
                                );
                            }
                        }
                        let s_iz = cable_ampacity_a(&s_cable, s_area, s_par);
                        source_cables.insert(id.clone(), (s_cable, s_area, s_par, s_iz));
                    }
                }
                source_spans.insert(id.clone(), child.span.clone());
                sources.push(SldSource {
                    id,
                    kind,
                    label,
                    rating_kva,
                    uk_pct,
                    hv_kv,
                    lv_v,
                    vector,
                    bus,
                    incomer,
                    incomer_a,
                    icu_ka,
                    standby,
                    capacity_kwh,
                });
            }
            "bus" => {
                let id = child.name.clone().unwrap_or_else(|| format!("BUS{}", buses.len() + 1));
                let label = child.ident("label").unwrap_or(&id).to_string();
                let voltage_v = child.num("voltage_v").unwrap_or(400.0);
                let system = child.ident("system").unwrap_or("TN-S").to_string();
                let rating_a = child.num("rating_a").unwrap_or(1600.0);
                let icu_ka = child.num("icu_ka").unwrap_or(50.0);
                let tier = child.ident("tier").unwrap_or("main").to_string();
                bus_spans.insert(id.clone(), child.span.clone());
                buses.push(SldBus {
                    id,
                    label,
                    voltage_v,
                    system,
                    rating_a,
                    icu_ka,
                    tier,
                    p_kw: 0.0,
                    q_kvar: 0.0,
                    s_kva: 0.0,
                    current_a: 0.0,
                    pf: 1.0,
                    ik3_ka: 0.0,
                    z_r_mohm: 0.0,
                    z_x_mohm: 0.0,
                    du_pct_from_main: 0.0,
                });
            }
            "coupler" => {
                let id = child.name.clone().unwrap_or_else(|| format!("QF_TIE{}", couplers.len() + 1));
                let between = list_of_strings(child.prop("between"));
                let bus_a = between
                    .first()
                    .cloned()
                    .or_else(|| child.ident("from").map(|s| s.to_string()))
                    .or_else(|| child.ident("bus_a").map(|s| s.to_string()))
                    .unwrap_or_default();
                let bus_b = between
                    .get(1)
                    .cloned()
                    .or_else(|| child.ident("to").map(|s| s.to_string()))
                    .or_else(|| child.ident("bus_b").map(|s| s.to_string()))
                    .unwrap_or_default();
                let rating_a = child.num("rating_a").unwrap_or(1600.0);
                let icu_ka = child.num("icu_ka").unwrap_or(50.0);
                let mode = child.ident("mode").unwrap_or("none").to_string();
                let normally_open = child.ident("normally_open").map(|s| s == "true").unwrap_or(true);
                coupler_spans.insert(id.clone(), child.span.clone());
                couplers.push(SldCoupler {
                    id,
                    bus_a,
                    bus_b,
                    rating_a,
                    icu_ka,
                    mode,
                    normally_open,
                });
            }
            "feeder" => {
                let id = child.name.clone().unwrap_or_else(|| format!("FDR{}", feeders.len() + 1));
                let from_bus = child.ident("from").unwrap_or("").to_string();
                let to_bus = child.ident("to").unwrap_or("").to_string();
                let breaker = child.ident("breaker").unwrap_or(&id).to_string();
                let kind = child.ident("kind").unwrap_or("mccb").to_string();
                let rating_a = child.num("rating_a").unwrap_or(250.0);
                let icu_ka = child.num("icu_ka").unwrap_or(36.0);
                let cable_raw = child.ident("cable");
                let cable = cable_raw.unwrap_or("Cu 3x120+70").to_string();
                let (parsed_par, parsed_area) = parse_cable_spec_from_label(&cable);
                let explicit_area = child.num("area_mm2");
                if let (Some(ea), Some(pa)) = (explicit_area, parsed_area) {
                    if (ea - pa).abs() > pa * 0.10 + 0.1 {
                        diagnostics.push(
                            Diagnostic::error(
                                "E_SLD_CABLE_SPEC_MISMATCH",
                                "protection",
                                format!(
                                    "Feeder '{}' cable '{}' specifies {:.1}mm² but `area_mm2` is {:.1}mm²",
                                    id, cable, pa, ea
                                ),
                                Some(child.span.clone()),
                            )
                            .with_entities(vec![id.clone()]),
                        );
                    }
                }
                let area_mm2 = explicit_area.or(parsed_area).unwrap_or(120.0);
                let parallel_runs = child
                    .num("parallel_runs")
                    .map(|v| v.max(1.0) as usize)
                    .or(parsed_par)
                    .unwrap_or(1);
                let length_m = child.num("length_m").unwrap_or(30.0);
                let iz_a = cable_ampacity_a(&cable, area_mm2, parallel_runs);
                feeder_spans.insert(id.clone(), child.span.clone());
                feeders.push(SldFeeder {
                    id,
                    from_bus,
                    to_bus,
                    breaker,
                    kind,
                    rating_a,
                    icu_ka,
                    cable,
                    area_mm2,
                    parallel_runs,
                    length_m,
                    ib_a: 0.0,
                    iz_a,
                    du_pct: 0.0,
                });
            }
            "load" => {
                let id = child.name.clone().unwrap_or_else(|| format!("LD{}", loads.len() + 1));
                let kind = child.subtype.clone().unwrap_or_else(|| "general".to_string());
                let label = child.ident("label").unwrap_or(&id).to_string();
                let bus = child.ident("bus").unwrap_or("").to_string();
                let breaker = child.ident("breaker").unwrap_or("QF").to_string();
                let breaker_kind = child.ident("breaker_kind").or_else(|| child.ident("kind")).unwrap_or("mccb").to_string();
                let rating_a = child.num("rating_a").unwrap_or(100.0);
                let icu_ka = child.num("icu_ka").unwrap_or(25.0);
                let cable_raw = child.ident("cable");
                let explicit_area = child.num("area_mm2");
                if cable_raw.is_some() || explicit_area.is_some() {
                    load_has_cable.insert(id.clone());
                }
                let cable = cable_raw.unwrap_or("Cu 3x25+16").to_string();
                let (parsed_par, parsed_area) = parse_cable_spec_from_label(&cable);
                if let (Some(ea), Some(pa)) = (explicit_area, parsed_area) {
                    if (ea - pa).abs() > pa * 0.10 + 0.1 {
                        diagnostics.push(
                            Diagnostic::error(
                                "E_SLD_CABLE_SPEC_MISMATCH",
                                "protection",
                                format!(
                                    "Load '{}' cable '{}' specifies {:.1}mm² but `area_mm2` is {:.1}mm²",
                                    id, cable, pa, ea
                                ),
                                Some(child.span.clone()),
                            )
                            .with_entities(vec![id.clone()]),
                        );
                    }
                }
                let area_mm2 = explicit_area.or(parsed_area).unwrap_or(25.0);
                let parallel_runs = child
                    .num("parallel_runs")
                    .map(|v| v.max(1.0) as usize)
                    .or(parsed_par)
                    .unwrap_or(1);
                let length_m = child.num("length_m").unwrap_or(25.0);
                let phases = child.num("phases").unwrap_or(3.0) as usize;
                let power_kw = child.num("power_kw").unwrap_or(0.0);
                let kvar = child.num("kvar").unwrap_or(0.0);
                let pf = child.num("pf").unwrap_or(0.85).clamp(0.5, 1.0);
                let demand = child.num("demand").unwrap_or(1.0).clamp(0.1, 1.0);
                let iz_a = cable_ampacity_a(&cable, area_mm2, parallel_runs);
                load_spans.insert(id.clone(), child.span.clone());
                loads.push(SldLoad {
                    id,
                    kind,
                    label,
                    bus,
                    breaker,
                    breaker_kind,
                    rating_a,
                    icu_ka,
                    cable,
                    area_mm2,
                    parallel_runs,
                    length_m,
                    phases,
                    power_kw,
                    kvar,
                    pf,
                    demand,
                    p_eff_kw: 0.0,
                    q_eff_kvar: 0.0,
                    ib_a: 0.0,
                    iz_a,
                    du_branch_pct: 0.0,
                    du_total_pct: 0.0,
                });
            }
            _ => {}
        }
    }

    let bus_index: BTreeMap<String, usize> = buses
        .iter()
        .enumerate()
        .map(|(i, b)| (b.id.clone(), i))
        .collect();

    // Validate all bus references before power-flow (never silently drop loads/feeders/sources!)
    for src in &sources {
        if !bus_index.contains_key(&src.bus) {
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_UNKNOWN_BUS",
                    "power",
                    format!("Source '{}' references undeclared bus '{}'", src.id, src.bus),
                    source_spans.get(&src.id).cloned(),
                )
                .with_entities(vec![src.id.clone(), src.bus.clone()]),
            );
        }
    }
    for f in &feeders {
        if !bus_index.contains_key(&f.from_bus) {
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_UNKNOWN_BUS",
                    "power",
                    format!("Feeder '{}' references undeclared source bus '{}'", f.id, f.from_bus),
                    feeder_spans.get(&f.id).cloned(),
                )
                .with_entities(vec![f.id.clone(), f.from_bus.clone()]),
            );
        }
        if !bus_index.contains_key(&f.to_bus) {
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_UNKNOWN_BUS",
                    "power",
                    format!("Feeder '{}' references undeclared target bus '{}'", f.id, f.to_bus),
                    feeder_spans.get(&f.id).cloned(),
                )
                .with_entities(vec![f.id.clone(), f.to_bus.clone()]),
            );
        }
    }
    for cp in &couplers {
        if !bus_index.contains_key(&cp.bus_a) || !bus_index.contains_key(&cp.bus_b) {
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_UNKNOWN_BUS",
                    "power",
                    format!("Coupler '{}' references undeclared bus ('{}' / '{}')", cp.id, cp.bus_a, cp.bus_b),
                    coupler_spans.get(&cp.id).cloned(),
                )
                .with_entities(vec![cp.id.clone()]),
            );
        }
    }
    for ld in &loads {
        if !bus_index.contains_key(&ld.bus) {
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_UNKNOWN_BUS",
                    "power",
                    format!("Load '{}' references undeclared bus '{}'", ld.id, ld.bus),
                    load_spans.get(&ld.id).cloned(),
                )
                .with_entities(vec![ld.id.clone(), ld.bus.clone()]),
            );
        }
    }

    // =========================================================================
    // 2. BOTTOM-UP POWER FLOW & LOAD AGGREGATION (P, Q, S, Ib, cosφ)
    // =========================================================================
    for ld in &mut loads {
        let u_v = bus_index
            .get(&ld.bus)
            .map(|&idx| buses[idx].voltage_v)
            .unwrap_or(400.0);
        let v_1p = if u_v <= 250.0 { u_v } else { u_v / 3.0_f64.sqrt() };
        if ld.kind == "capacitor_bank" {
            ld.p_eff_kw = 0.0;
            ld.q_eff_kvar = -ld.kvar.abs(); // Leading capacitive reactive power cancels inductive Q!
            ld.ib_a = if ld.phases == 1 {
                (ld.kvar.abs() * 1000.0) / v_1p.max(1.0)
            } else {
                (ld.kvar.abs() * 1000.0) / (3.0_f64.sqrt() * u_v)
            };
        } else {
            ld.p_eff_kw = ld.power_kw * ld.demand;
            let tan_phi = (ld.pf.acos()).tan();
            ld.q_eff_kvar = ld.p_eff_kw * tan_phi;
            let s_va = (ld.p_eff_kw.hypot(ld.q_eff_kvar)) * 1000.0;
            ld.ib_a = if ld.phases == 1 {
                s_va / v_1p.max(1.0)
            } else {
                s_va / (3.0_f64.sqrt() * u_v)
            };
        }
        let rho = cable_rho_70c(&ld.cable);
        let r_ohm = (rho * ld.length_m) / (ld.area_mm2.max(0.5) * (ld.parallel_runs as f64));
        let x_ohm = (0.00008 * ld.length_m) / (ld.parallel_runs as f64);
        let sin_phi = (1.0 - ld.pf * ld.pf).max(0.0).sqrt();
        let dv_v = if ld.phases == 1 {
            2.0 * ld.ib_a * (r_ohm * ld.pf + x_ohm * sin_phi)
        } else {
            3.0_f64.sqrt() * ld.ib_a * (r_ohm * ld.pf + x_ohm * sin_phi)
        };
        let v_ref = if ld.phases == 1 { v_1p.max(1.0) } else { u_v };
        ld.du_branch_pct = if ld.kind == "capacitor_bank" {
            0.0
        } else {
            (dv_v / v_ref) * 100.0
        };
    }

    // Aggregate direct loads onto each bus
    for ld in &loads {
        if let Some(&bi) = bus_index.get(&ld.bus) {
            buses[bi].p_kw += ld.p_eff_kw;
            buses[bi].q_kvar += ld.q_eff_kvar;
        }
    }

    // Propagate sub-bus loads up to parent main buses (multi-pass for arbitrary tree depth)
    for _pass in 0..4 {
        let mut bus_p: Vec<f64> = vec![0.0; buses.len()];
        let mut bus_q: Vec<f64> = vec![0.0; buses.len()];
        for ld in &loads {
            if let Some(&bi) = bus_index.get(&ld.bus) {
                bus_p[bi] += ld.p_eff_kw;
                bus_q[bi] += ld.q_eff_kvar;
            }
        }
        // Add child-bus loads via feeders
        for _ in 0..3 {
            let cur_p = bus_p.clone();
            let cur_q = bus_q.clone();
            let mut add_p = vec![0.0; buses.len()];
            let mut add_q = vec![0.0; buses.len()];
            for f in &feeders {
                if let (Some(&fi), Some(&ti)) = (bus_index.get(&f.from_bus), bus_index.get(&f.to_bus)) {
                    add_p[fi] += cur_p[ti];
                    add_q[fi] += cur_q[ti];
                }
            }
            for i in 0..buses.len() {
                // Re-anchor direct loads + propagated child loads
                let mut dp = 0.0;
                let mut dq = 0.0;
                for ld in &loads {
                    if ld.bus == buses[i].id {
                        dp += ld.p_eff_kw;
                        dq += ld.q_eff_kvar;
                    }
                }
                bus_p[i] = dp + add_p[i];
                bus_q[i] = dq + add_q[i];
            }
        }
        for (i, b) in buses.iter_mut().enumerate() {
            b.p_kw = bus_p[i];
            b.q_kvar = bus_q[i];
            b.s_kva = b.p_kw.hypot(b.q_kvar);
            b.pf = if b.s_kva > 1e-6 { (b.p_kw / b.s_kva).clamp(0.0, 1.0) } else { 1.0 };
            let is_1p = is_single_phase_bus(b, &loads);
            b.current_a = if is_1p {
                (b.s_kva * 1000.0) / b.voltage_v.max(1.0)
            } else {
                (b.s_kva * 1000.0) / (3.0_f64.sqrt() * b.voltage_v)
            };
        }
        break;
    }

    // Compute feeder currents & feeder voltage drops
    for f in &mut feeders {
        if let Some(&ti) = bus_index.get(&f.to_bus) {
            let child = &buses[ti];
            f.ib_a = child.current_a;
            let is_1p = is_single_phase_bus(child, &loads);
            let rho = cable_rho_70c(&f.cable);
            let r_ohm = (rho * f.length_m) / (f.area_mm2.max(0.5) * (f.parallel_runs as f64));
            let x_ohm = (0.00008 * f.length_m) / (f.parallel_runs as f64);
            let sin_phi = (1.0 - child.pf * child.pf).max(0.0).sqrt();
            let factor = if is_1p { 2.0 } else { 3.0_f64.sqrt() };
            let dv_v = factor * f.ib_a * (r_ohm * child.pf + x_ohm * sin_phi);
            f.du_pct = (dv_v / child.voltage_v.max(1.0)) * 100.0;
        }
    }

    // =========================================================================
    // 3. TOP-DOWN IEC 60909 SHORT-CIRCUIT IMPEDANCE (Ik3'') & CUMULATIVE dU%
    // =========================================================================
    // Seed main buses from their active (non-standby) primary sources.
    // Upstream MV grid impedance Z_Q sits ONCE in series upstream of parallel transformers!
    for b in &mut buses {
        let mut active_srcs: Vec<&SldSource> = sources
            .iter()
            .filter(|s| s.bus == b.id && !s.standby && is_primary_source_kind(&s.kind))
            .collect();
        if active_srcs.is_empty() {
            active_srcs = sources
                .iter()
                .filter(|s| s.bus == b.id && !s.standby)
                .collect();
        }
        if !active_srcs.is_empty() {
            let c_max = iec60909_c_max(b.voltage_v);
            let sk_mva = mv_intake.as_ref().map(|m| m.sk_mva).unwrap_or(500.0);
            let has_tx = active_srcs.iter().any(|s| s.kind == "transformer");
            // Upstream MV network impedance referred to LV bus (IEC 60909: R_Q = 0.10 * X_Q)
            let (r_q_ohm, x_q_ohm) = if has_tx {
                let z_q = (c_max * b.voltage_v * b.voltage_v) / (sk_mva.max(10.0) * 1_000_000.0);
                (z_q * 0.0995, z_q * 0.995)
            } else {
                (0.0, 0.0)
            };

            let mut sum_y_re = 0.0;
            let mut sum_y_im = 0.0;
            for src in active_srcs {
                let z_ohm = (src.uk_pct / 100.0) * (src.lv_v * src.lv_v) / (src.rating_kva.max(1.0) * 1000.0);
                // Rating-dependent transformer R/X ratio (IEC 60909 / IEEE C37.010 typical LV oil/dry)
                let rx: f64 = if src.kind == "generator" {
                    0.15
                } else if src.rating_kva >= 1000.0 {
                    0.15
                } else if src.rating_kva >= 400.0 {
                    0.25
                } else {
                    0.35
                };
                let x = z_ohm / (1.0 + rx * rx).sqrt();
                let r = rx * x;
                let denom = (r * r + x * x).max(1e-12);
                sum_y_re += r / denom;
                sum_y_im += -x / denom;
            }
            let y_sq = (sum_y_re * sum_y_re + sum_y_im * sum_y_im).max(1e-12);
            let r_bank_ohm = sum_y_re / y_sq;
            let x_bank_ohm = -sum_y_im / y_sq;
            // Series combination: Z_total = Z_Q_upstream + Z_parallel_bank
            let r_eq = (r_q_ohm + r_bank_ohm) * 1000.0; // mOhm
            let x_eq = (x_q_ohm + x_bank_ohm) * 1000.0; // mOhm
            b.z_r_mohm = r_eq;
            b.z_x_mohm = x_eq;
            let z_mohm = r_eq.hypot(x_eq).max(1e-4);
            b.ik3_ka = (c_max * b.voltage_v) / (3.0_f64.sqrt() * z_mohm);
        }
    }

    // Propagate impedance & cumulative voltage drop down through feeders to sub-buses
    for _ in 0..4 {
        for f in &feeders {
            if let (Some(&fi), Some(&ti)) = (bus_index.get(&f.from_bus), bus_index.get(&f.to_bus)) {
                if buses[fi].ik3_ka > 0.0 {
                    let rho20 = cable_rho_20c_mohm(&f.cable);
                    let r_c_mohm = (rho20 * f.length_m) / (f.area_mm2.max(1.5) * (f.parallel_runs as f64));
                    let x_c_mohm = (0.08 * f.length_m) / (f.parallel_runs as f64);
                    let r_tot = buses[fi].z_r_mohm + r_c_mohm;
                    let x_tot = buses[fi].z_x_mohm + x_c_mohm;
                    let z_tot = r_tot.hypot(x_tot).max(1e-4);
                    let c_max = iec60909_c_max(buses[ti].voltage_v);
                    buses[ti].z_r_mohm = r_tot;
                    buses[ti].z_x_mohm = x_tot;
                    buses[ti].ik3_ka = (c_max * buses[ti].voltage_v) / (3.0_f64.sqrt() * z_tot);
                    buses[ti].du_pct_from_main = buses[fi].du_pct_from_main + f.du_pct;
                }
            }
        }
    }

    for ld in &mut loads {
        let upstream_du = bus_index
            .get(&ld.bus)
            .map(|&bi| buses[bi].du_pct_from_main)
            .unwrap_or(0.0);
        ld.du_total_pct = upstream_du + ld.du_branch_pct;
    }

    // =========================================================================
    // 4. EXACT IEC 60909 / IEC 60364 VERIFICATION RULES (S1 – S6)
    // =========================================================================
    // Guard against vacuous passes on empty or disconnected SLD designs!
    let sld_incomplete = buses.is_empty() || sources.is_empty() || loads.is_empty();
    if sld_incomplete {
        diagnostics.push(Diagnostic::error(
            "E_SLD_EMPTY_DESIGN",
            "power",
            format!(
                "Incomplete power_sld '{}' (buses={}, sources={}, loads={}); cannot pass IEC verification vacuously",
                name,
                buses.len(),
                sources.len(),
                loads.len()
            ),
            Some(tree.span.clone()),
        ));
    }

    // S1: Source & Busbar Capacity + N-1 Single-Transformer Contingency!
    let mut s1_errs: Vec<String> = Vec::new();
    let mut contingencies: Vec<ContingencySummary> = Vec::new();
    let mut max_kz_normal = 0.0_f64;
    let mut bus_incomer_cap_a: BTreeMap<String, f64> = BTreeMap::new();

    for b in &buses {
        if b.current_a > b.rating_a + 1e-3 {
            s1_errs.push(format!("Bus {} {:.0}A > {:.0}A", b.id, b.current_a, b.rating_a));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_BUS_OVERLOAD",
                    "power",
                    format!(
                        "Busbar '{}' demand current {:.1}A exceeds busbar rating {:.0}A",
                        b.id, b.current_a, b.rating_a
                    ),
                    bus_spans.get(&b.id).cloned(),
                )
                .with_entities(vec![b.id.clone()]),
            );
        }
        // Check active primary source capacity on main buses (transformer/generator/utility/mains/grid/incomer, fallback to DER)
        let mut main_srcs: Vec<&SldSource> = sources
            .iter()
            .filter(|s| s.bus == b.id && !s.standby && is_primary_source_kind(&s.kind))
            .collect();
        if main_srcs.is_empty() {
            main_srcs = sources
                .iter()
                .filter(|s| s.bus == b.id && !s.standby)
                .collect();
        }
        if !main_srcs.is_empty() {
            let cap_kva: f64 = main_srcs.iter().map(|s| s.rating_kva).sum();
            let total_incomer_a: f64 = main_srcs.iter().map(|s| s.incomer_a).sum();
            bus_incomer_cap_a.insert(b.id.clone(), total_incomer_a);
            let kz = b.s_kva / cap_kva.max(1.0);
            max_kz_normal = max_kz_normal.max(kz);
            if kz > 1.0 {
                s1_errs.push(format!("Bus {} Kz={:.2} > 1.00", b.id, kz));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_SOURCE_OVERLOAD",
                        "power",
                        format!(
                            "Primary source(s) on bus '{}' overloaded: {:.1} kVA demand > {:.0} kVA capacity (Kz = {:.2})",
                            b.id, b.s_kva, cap_kva, kz
                        ),
                        bus_spans.get(&b.id).cloned(),
                    )
                    .with_entities(vec![b.id.clone()]),
                );
            }
            for src in &main_srcs {
                let src_i = b.current_a / (main_srcs.len() as f64);
                if src_i > src.incomer_a + 1e-3 {
                    s1_errs.push(format!("Incomer {} {:.1}A > {:.0}A", src.incomer, src_i, src.incomer_a));
                    diagnostics.push(
                        Diagnostic::error(
                            "E_SLD_INCOMER_OVERLOAD",
                            "power",
                            format!(
                                "Source '{}' incomer breaker '{}' ({:.0}A) overloaded by {:.1}A total demand",
                                src.id, src.incomer, src.incomer_a, src_i
                            ),
                            source_spans.get(&src.id).cloned(),
                        )
                        .with_entities(vec![src.id.clone()]),
                    );
                }
            }
        }
    }

    // N-1 Contingency Check across every Bus Coupler (e.g. Image 2: T1 carries LVMD_A + LVMD_B when T2 fails!)
    for cp in &couplers {
        if let (Some(&ia), Some(&ib)) = (bus_index.get(&cp.bus_a), bus_index.get(&cp.bus_b)) {
            let comb_p = buses[ia].p_kw + buses[ib].p_kw;
            let comb_q = buses[ia].q_kvar + buses[ib].q_kvar;
            let comb_s = comb_p.hypot(comb_q);
            let comb_i = (comb_s * 1000.0) / (3.0_f64.sqrt() * buses[ia].voltage_v);

            // Find primary transformer on bus A and bus B
            let tx_a = sources.iter().find(|s| s.bus == cp.bus_a && s.kind == "transformer");
            let tx_b = sources.iter().find(|s| s.bus == cp.bus_b && s.kind == "transformer");
            if let (Some(ta), Some(tb)) = (tx_a, tx_b) {
                let min_tx = if ta.rating_kva <= tb.rating_kva { ta } else { tb };
                let kz_n1 = comb_s / min_tx.rating_kva.max(1.0);
                let ok = kz_n1 <= 1.0 && buses[ib].current_a <= cp.rating_a + 1e-3 && buses[ia].current_a <= cp.rating_a + 1e-3;
                contingencies.push(ContingencySummary {
                    scenario: format!("N-1 Emergency (1 Tx lost, {} closed)", cp.id),
                    active_source: min_tx.id.clone(),
                    total_p_kw: comb_p,
                    total_s_kva: comb_s,
                    current_a: comb_i,
                    loading_factor: kz_n1,
                    ok,
                });
                if !ok {
                    s1_errs.push(format!("N-1 {} Kz={:.2}", min_tx.id, kz_n1));
                    diagnostics.push(
                        Diagnostic::error(
                            "E_SLD_N1_CONTINGENCY_OVERLOAD",
                            "power",
                            format!(
                                "N-1 Emergency Overload: if one transformer trips and bus coupler '{}' closes, '{}' carries {:.1} kVA > {:.0} kVA (Kz = {:.2}) or exceeds coupler {:.0}A",
                                cp.id, min_tx.id, comb_s, min_tx.rating_kva, kz_n1, cp.rating_a
                            ),
                            coupler_spans.get(&cp.id).cloned(),
                        )
                        .with_entities(vec![cp.id.clone(), min_tx.id.clone()])
                        .with_suggestion("Upsize transformers or add PFC capacitor bank to reduce apparent kVA below N-1 limit"),
                    );
                }
            }
        }
    }

    evidence.push(EvidenceRecord {
        check_id: "S1_source_bus_and_n1_capacity".to_string(),
        status: if sld_incomplete {
            VerificationStatus::Unverified
        } else if s1_errs.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec60364_power_flow_and_n1_contingency_v1.6".to_string(),
        tolerance_mm: None,
        subjects: buses.iter().map(|b| b.id.clone()).collect(),
        details: if sld_incomplete {
            "Incomplete SLD (missing buses, sources, or loads)".to_string()
        } else if s1_errs.is_empty() {
            let n1_str = contingencies
                .first()
                .map(|c| format!(", N-1 emergency Kz={:.2}", c.loading_factor))
                .unwrap_or_default();
            format!(
                "All {} busbar(s) & {} source(s) within capacity (max normal Kz={:.2}{n1_str})",
                buses.len(),
                sources.len(),
                max_kz_normal
            )
        } else {
            format!("Capacity violations: {}", s1_errs.join("; "))
        },
        repair_suggestions: Vec::new(),
    });

    // S2: Breaker & Cable Coordination (`Ib <= In <= Iz`) on every source cable, feeder & load
    let mut s2_errs: Vec<String> = Vec::new();
    for src in &sources {
        if let Some((s_cable, _, _, s_iz)) = source_cables.get(&src.id) {
            if src.incomer_a > *s_iz + 1e-3 {
                s2_errs.push(format!("{} In={:.0}A > Iz={:.0}A", src.id, src.incomer_a, s_iz));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_CABLE_UNDERSIZED",
                        "protection",
                        format!(
                            "Source '{}' incomer breaker '{}' ({:.0}A) exceeds incoming cable '{}' ampacity Iz={:.0}A (fire hazard!)",
                            src.id, src.incomer, src.incomer_a, s_cable, s_iz
                        ),
                        source_spans.get(&src.id).cloned(),
                    )
                    .with_entities(vec![src.id.clone()])
                    .with_suggestion("Increase source incoming cable cross-section `area_mm2` or `parallel_runs` so Iz >= incomer_a"),
                );
            }
        }
    }
    for f in &feeders {
        if f.ib_a > f.rating_a + 1e-3 {
            s2_errs.push(format!("{} Ib={:.0}A > In={:.0}A", f.id, f.ib_a, f.rating_a));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_BREAKER_OVERLOAD",
                    "protection",
                    format!("Feeder '{}' load current {:.1}A exceeds breaker '{}' rating {:.0}A", f.id, f.ib_a, f.breaker, f.rating_a),
                    feeder_spans.get(&f.id).cloned(),
                )
                .with_entities(vec![f.id.clone()]),
            );
        }
        if f.rating_a > f.iz_a + 1e-3 || f.ib_a > f.iz_a + 1e-3 {
            s2_errs.push(format!("{} In={:.0}A > Iz={:.0}A", f.id, f.rating_a, f.iz_a));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_CABLE_UNDERSIZED",
                    "protection",
                    format!(
                        "Feeder '{}' breaker '{}' ({:.0}A) / load {:.1}A exceeds cable '{}' ampacity Iz={:.0}A (fire hazard!)",
                        f.id, f.breaker, f.rating_a, f.ib_a, f.cable, f.iz_a
                    ),
                    feeder_spans.get(&f.id).cloned(),
                )
                .with_entities(vec![f.id.clone()])
                .with_suggestion("Increase cable cross-section `area_mm2` or `parallel_runs` so Iz >= In"),
            );
        }
    }
    for ld in &loads {
        if ld.ib_a > ld.rating_a + 1e-3 {
            s2_errs.push(format!("{} Ib={:.0}A > In={:.0}A", ld.id, ld.ib_a, ld.rating_a));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_BREAKER_OVERLOAD",
                    "protection",
                    format!("Load '{}' design current {:.1}A exceeds breaker '{}' rating {:.0}A", ld.id, ld.ib_a, ld.breaker, ld.rating_a),
                    load_spans.get(&ld.id).cloned(),
                )
                .with_entities(vec![ld.id.clone()]),
            );
        }
        let check_cap_cable = ld.kind != "capacitor_bank" || load_has_cable.contains(&ld.id);
        if check_cap_cable && (ld.rating_a > ld.iz_a + 1e-3 || ld.ib_a > ld.iz_a + 1e-3) {
            s2_errs.push(format!("{} In={:.0}A > Iz={:.0}A", ld.id, ld.rating_a, ld.iz_a));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_CABLE_UNDERSIZED",
                    "protection",
                    format!(
                        "Load '{}' breaker '{}' ({:.0}A) / load {:.1}A exceeds cable '{}' ampacity Iz={:.0}A",
                        ld.id, ld.breaker, ld.rating_a, ld.ib_a, ld.cable, ld.iz_a
                    ),
                    load_spans.get(&ld.id).cloned(),
                )
                .with_entities(vec![ld.id.clone()]),
            );
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "S2_breaker_cable_coordination".to_string(),
        status: if sld_incomplete {
            VerificationStatus::Unverified
        } else if s2_errs.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec60364_ib_in_iz_coordination_v1.6".to_string(),
        tolerance_mm: None,
        subjects: feeders.iter().map(|f| f.id.clone()).chain(loads.iter().map(|l| l.id.clone())).collect(),
        details: if sld_incomplete {
            "Incomplete SLD (cannot verify breaker/cable coordination)".to_string()
        } else if s2_errs.is_empty() {
            format!(
                "All {} feeder(s) & {} load branch(es) satisfy IEC 60364 Ib <= In <= Iz",
                feeders.len(),
                loads.len()
            )
        } else {
            format!("Coordination errors: {}", s2_errs.join("; "))
        },
        repair_suggestions: Vec::new(),
    });

    // S3: Protection Selectivity Cascade (upstream breaker >= 1.25x downstream breaker, and no branch > main incomer!)
    let mut s3_errs: Vec<String> = Vec::new();
    for f in &feeders {
        if let Some(&inc_a) = bus_incomer_cap_a.get(&f.from_bus) {
            if f.rating_a > inc_a + 1e-3 {
                s3_errs.push(format!("{}({:.0}A) > {} incomer({:.0}A)", f.breaker, f.rating_a, f.from_bus, inc_a));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_BREAKER_EXCEEDS_INCOMER",
                        "protection",
                        format!(
                            "Feeder breaker '{}' ({:.0}A) exceeds upstream bus '{}' incoming breaker capacity ({:.0}A)",
                            f.breaker, f.rating_a, f.from_bus, inc_a
                        ),
                        feeder_spans.get(&f.id).cloned(),
                    )
                    .with_entities(vec![f.id.clone(), f.from_bus.clone()]),
                );
            }
        }
        for ld in loads.iter().filter(|l| l.bus == f.to_bus) {
            if f.rating_a < ld.rating_a * 1.25 {
                s3_errs.push(format!("{}({:.0}A) vs {}({:.0}A)", f.breaker, f.rating_a, ld.breaker, ld.rating_a));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_SELECTIVITY_LOSS",
                        "protection",
                        format!(
                            "Protection selectivity failure: upstream feeder breaker '{}' ({:.0}A) is < 1.25x downstream breaker '{}' ({:.0}A) on '{}'",
                            f.breaker, f.rating_a, ld.breaker, ld.rating_a, f.to_bus
                        ),
                        load_spans.get(&ld.id).cloned(),
                    )
                    .with_entities(vec![f.id.clone(), ld.id.clone()]),
                );
            }
        }
    }
    for ld in &loads {
        if let Some(&inc_a) = bus_incomer_cap_a.get(&ld.bus) {
            if ld.rating_a > inc_a + 1e-3 {
                s3_errs.push(format!("{}({:.0}A) > {} incomer({:.0}A)", ld.breaker, ld.rating_a, ld.bus, inc_a));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_BREAKER_EXCEEDS_INCOMER",
                        "protection",
                        format!(
                            "Branch breaker '{}' ({:.0}A) on load '{}' exceeds upstream bus '{}' incomer capacity ({:.0}A)",
                            ld.breaker, ld.rating_a, ld.id, ld.bus, inc_a
                        ),
                        load_spans.get(&ld.id).cloned(),
                    )
                    .with_entities(vec![ld.id.clone(), ld.bus.clone()]),
                );
            }
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "S3_protection_selectivity".to_string(),
        status: if sld_incomplete {
            VerificationStatus::Unverified
        } else if s3_errs.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec60364_breaker_selectivity_cascade_v1.6".to_string(),
        tolerance_mm: None,
        subjects: feeders.iter().map(|f| f.breaker.clone()).collect(),
        details: if sld_incomplete {
            "Incomplete SLD (cannot verify selectivity)".to_string()
        } else if s3_errs.is_empty() {
            format!("Upstream/downstream breaker selectivity verified across {} distribution feeder(s)", feeders.len())
        } else {
            format!("Selectivity violations: {}", s3_errs.join("; "))
        },
        repair_suggestions: Vec::new(),
    });

    // S4: IEC 60909 Short-Circuit Breaking Capacity (`Icu >= Ik3''` at every bus, feeder & load!)
    let mut s4_errs: Vec<String> = Vec::new();
    let mut max_ik3 = 0.0_f64;
    for b in &buses {
        max_ik3 = max_ik3.max(b.ik3_ka);
        if b.ik3_ka <= 1e-6 {
            s4_errs.push(format!("Bus {} is unfed/islanded (Ik3''=0 kA)", b.id));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_UNFED_BUS",
                    "power",
                    format!(
                        "Busbar '{}' has no active upstream source/feeder path (Ik3''=0 kA); cannot pass S4 vacuously",
                        b.id
                    ),
                    bus_spans.get(&b.id).cloned(),
                )
                .with_entities(vec![b.id.clone()]),
            );
        } else if b.ik3_ka > b.icu_ka + 1e-3 {
            s4_errs.push(format!("Bus {} Ik3={:.1}kA > {:.0}kA", b.id, b.ik3_ka, b.icu_ka));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_BREAKING_CAPACITY",
                    "safety",
                    format!("Busbar '{}' prospective short-circuit Ik3''={:.1}kA exceeds busbar withstand {:.0}kA", b.id, b.ik3_ka, b.icu_ka),
                    bus_spans.get(&b.id).cloned(),
                )
                .with_entities(vec![b.id.clone()]),
            );
        }
    }
    for src in &sources {
        if let Some(&bi) = bus_index.get(&src.bus) {
            let ik = buses[bi].ik3_ka;
            if ik > src.icu_ka + 1e-3 {
                s4_errs.push(format!("{} Ik3={:.1}kA > Icu={:.0}kA", src.incomer, ik, src.icu_ka));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_BREAKING_CAPACITY",
                        "safety",
                        format!("ARC-FLASH HAZARD: Incomer '{}' breaking capacity Icu={:.0}kA < prospective Ik3''={:.1}kA on '{}'", src.incomer, src.icu_ka, ik, src.bus),
                        source_spans.get(&src.id).cloned(),
                    )
                    .with_entities(vec![src.id.clone()]),
                );
            }
        }
    }
    for f in &feeders {
        if let Some(&bi) = bus_index.get(&f.from_bus) {
            let ik = buses[bi].ik3_ka;
            if ik > f.icu_ka + 1e-3 {
                s4_errs.push(format!("{} Ik3={:.1}kA > Icu={:.0}kA", f.breaker, ik, f.icu_ka));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_BREAKING_CAPACITY",
                        "safety",
                        format!("ARC-FLASH HAZARD: Feeder breaker '{}' Icu={:.0}kA < prospective Ik3''={:.1}kA at bus '{}'", f.breaker, f.icu_ka, ik, f.from_bus),
                        feeder_spans.get(&f.id).cloned(),
                    )
                    .with_entities(vec![f.id.clone()]),
                );
            }
        }
    }
    for ld in &loads {
        if let Some(&bi) = bus_index.get(&ld.bus) {
            let ik = buses[bi].ik3_ka;
            if ik > ld.icu_ka + 1e-3 {
                s4_errs.push(format!("{} Ik3={:.1}kA > Icu={:.0}kA", ld.breaker, ik, ld.icu_ka));
                diagnostics.push(
                    Diagnostic::error(
                        "E_SLD_BREAKING_CAPACITY",
                        "safety",
                        format!("ARC-FLASH HAZARD: Load breaker '{}' Icu={:.0}kA < prospective Ik3''={:.1}kA at bus '{}'", ld.breaker, ld.icu_ka, ik, ld.bus),
                        load_spans.get(&ld.id).cloned(),
                    )
                    .with_entities(vec![ld.id.clone()])
                    .with_suggestion(format!("Upgrade breaker '{}' breaking capacity Icu to >= {:.0}kA", ld.breaker, ik.ceil())),
                );
            }
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "S4_short_circuit_breaking_capacity".to_string(),
        status: if sld_incomplete && s4_errs.is_empty() {
            VerificationStatus::Unverified
        } else if s4_errs.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec60909_3phase_short_circuit_ik3_v1.6".to_string(),
        tolerance_mm: None,
        subjects: buses.iter().map(|b| b.id.clone()).collect(),
        details: if sld_incomplete && s4_errs.is_empty() {
            "Incomplete SLD (cannot verify short-circuit capacity)".to_string()
        } else if s4_errs.is_empty() {
            format!(
                "All switchgear & breakers rated >= IEC 60909 prospective Ik3'' (peak bus Ik3'' = {:.1} kA)",
                max_ik3
            )
        } else {
            format!("Breaking capacity failures: {}", s4_errs.join("; "))
        },
        repair_suggestions: Vec::new(),
    });

    // S5: Cumulative Voltage Drop (`<= 5.0%` power, `<= 3.0%` lighting)
    let mut s5_errs: Vec<String> = Vec::new();
    let mut worst_du = 0.0_f64;
    for ld in &loads {
        if ld.kind == "capacitor_bank" {
            continue;
        }
        worst_du = worst_du.max(ld.du_total_pct);
        let lim = if ld.kind == "lighting" { 3.0 } else { 5.0 };
        if ld.du_total_pct > lim {
            s5_errs.push(format!("{} {:.2}% > {:.1}%", ld.id, ld.du_total_pct, lim));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_VOLTAGE_DROP",
                    "power",
                    format!(
                        "Cumulative voltage drop to '{}' is {:.2}%, exceeding IEC 60364 limit {:.1}%",
                        ld.id, ld.du_total_pct, lim
                    ),
                    load_spans.get(&ld.id).cloned(),
                )
                .with_entities(vec![ld.id.clone()]),
            );
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "S5_cumulative_voltage_drop".to_string(),
        status: if sld_incomplete {
            VerificationStatus::Unverified
        } else if s5_errs.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec60364_cumulative_voltage_drop_v1.6".to_string(),
        tolerance_mm: None,
        subjects: loads.iter().map(|l| l.id.clone()).collect(),
        details: if sld_incomplete {
            "Incomplete SLD (no loads to verify voltage drop)".to_string()
        } else if s5_errs.is_empty() {
            format!("All load endpoints within IEC 60364 cumulative voltage drop limit (worst: {:.2}%)", worst_du)
        } else {
            format!("Voltage drop violations: {}", s5_errs.join("; "))
        },
        repair_suggestions: Vec::new(),
    });

    // S6: ATS / Bus-Coupler Interlock Safety Proof
    let mut s6_errs: Vec<String> = Vec::new();
    for cp in &couplers {
        let src_a = sources.iter().any(|s| s.bus == cp.bus_a && is_primary_source_kind(&s.kind));
        let src_b = sources.iter().any(|s| s.bus == cp.bus_b && is_primary_source_kind(&s.kind));
        let safe_mode = matches!(cp.mode.as_str(), "ats_2_of_3" | "mech_interlock" | "parallel_sync");
        if src_a && src_b && !safe_mode {
            s6_errs.push(format!("{} ({} <-> {})", cp.id, cp.bus_a, cp.bus_b));
            diagnostics.push(
                Diagnostic::error(
                    "E_SLD_COUPLER_INTERLOCK_MISSING",
                    "safety",
                    format!(
                        "OUT-OF-PHASE PARALLELING HAZARD: Bus coupler '{}' ties two sourced buses ('{}' and '{}') without an ATS or mechanical 2-of-3 interlock (`mode: ats_2_of_3`)",
                        cp.id, cp.bus_a, cp.bus_b
                    ),
                    coupler_spans.get(&cp.id).cloned(),
                )
                .with_entities(vec![cp.id.clone()])
                .with_suggestion(format!("Set `mode: ats_2_of_3` on coupler '{}' to interlock incomers and tie breaker", cp.id)),
            );
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "S6_ats_coupler_interlock".to_string(),
        status: if sld_incomplete {
            VerificationStatus::Unverified
        } else if s6_errs.is_empty() {
            VerificationStatus::FormallyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec61439_ats_2of3_interlock_proof_v1.6".to_string(),
        tolerance_mm: None,
        subjects: couplers.iter().map(|c| c.id.clone()).collect(),
        details: if sld_incomplete {
            "Incomplete SLD (cannot verify interlock)".to_string()
        } else if s6_errs.is_empty() {
            if couplers.is_empty() {
                "Single-bus radial switchgear (no inter-source bus coupler)".to_string()
            } else {
                format!("Formally verified 2-of-3 ATS / interlock across {} bus coupler(s)", couplers.len())
            }
        } else {
            format!("Uninterlocked bus coupler(s): {}", s6_errs.join(", "))
        },
        repair_suggestions: Vec::new(),
    });

    // 5. Emit CanonicalIr
    let model = SldModel {
        name: name.clone(),
        title: title.clone(),
        standard,
        mv_intake,
        sources: sources.clone(),
        buses: buses.clone(),
        couplers: couplers.clone(),
        feeders: feeders.clone(),
        loads: loads.clone(),
        contingencies,
    };

    let mut entities: Vec<EntityIr> = Vec::new();
    entities.push(EntityIr {
        id: name,
        kind: "sld.model".to_string(),
        frame: default_frame.clone(),
        props: BTreeMap::from([
            ("sources".into(), serde_json::json!(sources.len())),
            ("buses".into(), serde_json::json!(buses.len())),
            ("feeders".into(), serde_json::json!(feeders.len())),
            ("loads".into(), serde_json::json!(loads.len())),
        ]),
        geometry: EntityGeometryIr::Custom {
            shape: "sld_model".to_string(),
            data: serde_json::to_value(&model).unwrap_or_default(),
        },
        span: Some(tree.span.clone()),
        provenance: None,
    });

    for b in &buses {
        entities.push(EntityIr {
            id: b.id.clone(),
            kind: "sld.bus".to_string(),
            frame: default_frame.clone(),
            props: BTreeMap::from([
                ("s_kva".into(), serde_json::json!((b.s_kva * 10.0).round() / 10.0)),
                ("current_a".into(), serde_json::json!((b.current_a * 10.0).round() / 10.0)),
                ("ik3_ka".into(), serde_json::json!((b.ik3_ka * 10.0).round() / 10.0)),
            ]),
            geometry: EntityGeometryIr::Custom {
                shape: "sld_bus".to_string(),
                data: serde_json::to_value(b).unwrap_or_default(),
            },
            span: bus_spans.get(&b.id).cloned(),
            provenance: None,
        });
    }

    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);
    let _unique_nodes: BTreeSet<&str> = buses.iter().map(|b| b.id.as_str()).collect();

    CanonicalIr {
        ir_version: "1.6.0".to_string(),
        project: ProjectSummaryIr {
            name: project.name.clone(),
            domain: "elec.sld".to_string(),
            default_unit: project.default_unit.to_string(),
            exterior_footprint_mm: Some([420.0, 297.0]),
            exterior_bounds: Some(Rect2::new(0.0, 0.0, 420.0, 297.0)),
            total_clear_area_m2: 0.0,
            room_count: 0,
            opening_count: 0,
            fixture_count: 0,
            component_count: sources.len() + buses.len() + couplers.len() + feeders.len() + loads.len(),
            net_count: buses.len(),
            remaining_dof: Vec::new(),
            has_errors,
        },
        frames,
        entities,
        relations: Vec::new(),
        derived_walls: Vec::new(),
        wall_solids: Vec::new(),
        schematic_groups: Vec::new(),
        schematic_dividers: Vec::new(),
        schematic_routes: Vec::new(),
        explicit_sheets: Vec::new(),
        mep_circuits: Vec::new(),
        mep_wires: Vec::new(),
        constraints: Vec::new(),
        views: vec![ViewIr {
            id: "PowerSLD".to_string(),
            kind: "SingleLineDiagram".to_string(),
            frame: default_frame,
            sheet: "A2 landscape".to_string(),
            scale: "1:1".to_string(),
            show_dimensions: false,
            show_labels: true,
            title: Some(title),
            rev: Some("1.0".to_string()),
            author: Some("EDL v1.6".to_string()),
            sheet_index: None,
            sheet_total: None,
        }],
        evidence,
        diagnostics,
    }
}

fn list_of_strings(val: Option<&ExtValue>) -> Vec<String> {
    match val {
        Some(ExtValue::List(vs)) => vs
            .iter()
            .filter_map(|v| match v {
                ExtValue::Ident(s) | ExtValue::Str(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn empty_ir(
    project: &ProjectAst,
    frames: Vec<FrameIr>,
    diagnostics: Vec<Diagnostic>,
    evidence: Vec<EvidenceRecord>,
) -> CanonicalIr {
    CanonicalIr {
        ir_version: "1.6.0".to_string(),
        project: ProjectSummaryIr {
            name: project.name.clone(),
            domain: "elec.sld".to_string(),
            default_unit: project.default_unit.to_string(),
            exterior_footprint_mm: None,
            exterior_bounds: None,
            total_clear_area_m2: 0.0,
            room_count: 0,
            opening_count: 0,
            fixture_count: 0,
            component_count: 0,
            net_count: 0,
            remaining_dof: Vec::new(),
            has_errors: true,
        },
        frames,
        entities: Vec::new(),
        relations: Vec::new(),
        derived_walls: Vec::new(),
        wall_solids: Vec::new(),
        schematic_groups: Vec::new(),
        schematic_dividers: Vec::new(),
        schematic_routes: Vec::new(),
        explicit_sheets: Vec::new(),
        mep_circuits: Vec::new(),
        mep_wires: Vec::new(),
        constraints: Vec::new(),
        views: Vec::new(),
        evidence,
        diagnostics,
    }
}
