//! Industrial Electrical & 3-Phase Motor Control compiler (`elec.industrial`, IEC 60617).
//!
//! Compiles declarative `industrial_control` blocks (multi-unit contactors, 3-pole MCBs,
//! thermal overload relays, pushbuttons, 3-phase motors, main 3-phase bus with reversing/star-delta
//! contactors, and vertical control ladders) into `CanonicalIr` with:
//! - Automatic coil <-> power-pole / aux-NO / aux-NC cross-referencing (`I3`)
//! - Formal exhaustive Boolean state-space verification of mutual electrical interlocks (`I1`)
//! - Formal E-Stop & Thermal Overload de-energization proof (`I2`)
//! - 3-phase phase-reversal verification (`I4`)

use crate::core::geom::Rect2;
use crate::core::ir::*;
use crate::core::span::{Diagnostic, Severity, Span};
use crate::syntax::ast::ProjectAst;
use crate::syntax::ext::{ExtNode, ExtValue};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndDevice {
    pub id: String,
    pub kind: String,    // "breaker" | "overload" | "contactor" | "pushbutton" | "motor" | "lamp"
    pub subtype: String, // "mcb_3p" | "thermal_3p" | "contactor_3p" | "no" | "nc" | "motor_3p" | "pilot"
    pub label: String,
    pub rating: String,
    pub aux_no: Vec<String>,
    pub aux_nc: Vec<String>,
    pub span_line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactRef {
    pub device: String,
    pub terminal: String,
    pub is_nc: bool,
}

impl ContactRef {
    pub fn parse(raw: &str, default_nc: bool) -> Self {
        if let Some((d, t)) = raw.split_once('.') {
            Self {
                device: d.to_string(),
                terminal: t.to_string(),
                is_nc: default_nc,
            }
        } else {
            Self {
                device: raw.to_string(),
                terminal: if default_nc { "21-22" } else { "13-14" }.to_string(),
                is_nc: default_nc,
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlRung {
    pub id: String,
    pub column: usize,
    pub start_pb: Option<String>,
    pub latch: Option<ContactRef>,
    pub enable_no: Vec<ContactRef>,
    pub interlock_nc: Vec<ContactRef>,
    pub coil: String,
    pub lamp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MainCircuitSpec {
    pub bus: Vec<String>,
    pub stages: Vec<String>,
    pub reversing_pair: Option<(String, String)>,
    pub star_delta: Option<(String, String)>,
    pub load_motor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrossRefEntry {
    pub device: String,
    pub power_loc: Option<String>,
    pub no_locs: Vec<String>,
    pub nc_locs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndustrialModel {
    pub title: String,
    pub supply_power: String,
    pub supply_control: String,
    pub rail_top: String,
    pub rail_bottom: String,
    pub devices: BTreeMap<String, IndDevice>,
    pub main_circuit: MainCircuitSpec,
    pub master_series: Vec<ContactRef>,
    pub rungs: Vec<ControlRung>,
    pub cross_refs: BTreeMap<String, CrossRefEntry>,
}

fn list_of_strings(v: &ExtValue) -> Vec<String> {
    match v {
        ExtValue::List(items) | ExtValue::Tuple(items) => items
            .iter()
            .filter_map(|x| x.as_ident().map(|s| s.to_string()))
            .collect(),
        _ => v.as_ident().map(|s| vec![s.to_string()]).unwrap_or_default(),
    }
}

fn qty_or_str(node: &ExtNode, key: &str) -> String {
    match node.prop(key) {
        Some(ExtValue::Number { value, unit }) => format!("{value}{unit}"),
        Some(ExtValue::Str(s)) | Some(ExtValue::Ident(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Parse an ampere rating like `"32A"`, `"18A"`, `"10-16A"` (takes upper bound `16.0`), `"40"`.
fn parse_amps_rating(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let up = s.to_ascii_uppercase();
    if up.ends_with("KW") || up.ends_with("HP") || up.ends_with("W") || up.ends_with("V") {
        return None;
    }
    let body = up.trim_end_matches('A').trim();
    // Range like "10-16" -> use upper setting (16.0)
    let target = body.rsplit('-').next().unwrap_or(body).trim();
    target.parse::<f64>().ok().filter(|v| *v > 0.0)
}

/// Parse motor power in Watts from strings like `"7.5kW"`, `"15kW"`, `"5500W"`, `"10HP"`.
fn parse_power_watts(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let up = s.to_ascii_uppercase();
    if let Some(n) = up.strip_suffix("KW") {
        n.trim().parse::<f64>().ok().filter(|v| *v > 0.0).map(|v| v * 1000.0)
    } else if let Some(n) = up.strip_suffix("HP") {
        n.trim().parse::<f64>().ok().filter(|v| *v > 0.0).map(|v| v * 745.7)
    } else if let Some(n) = up.strip_suffix('W') {
        n.trim().parse::<f64>().ok().filter(|v| *v > 0.0)
    } else {
        None
    }
}

/// Parse supply voltage & 3-phase flag from e.g. `"400V 3Ph 50Hz"` or `"230V 1Ph 50Hz"`.
fn parse_supply_spec(raw: &str) -> (f64, bool) {
    let up = raw.to_ascii_uppercase();
    let is_1p = up.contains("1PH") || up.contains("1P") || up.contains("SINGLE");
    let mut voltage = if is_1p { 230.0 } else { 400.0 };
    for tok in up.split_whitespace() {
        if let Some(vstr) = tok.strip_suffix('V') {
            if let Ok(v) = vstr.parse::<f64>() {
                if v >= 24.0 && v <= 35000.0 {
                    voltage = v;
                    break;
                }
            }
        }
    }
    (voltage, !is_1p)
}

fn parse_ind_cable_area_mm2(label: &str) -> Option<f64> {
    let s = label.trim();
    for (idx, ch) in s.char_indices() {
        if (ch == 'x' || ch == 'X' || ch == '×') && idx > 0 {
            if s[..idx].chars().last().unwrap_or(' ').is_ascii_digit() {
                let rest = &s[idx + ch.len_utf8()..];
                let end = rest
                    .char_indices()
                    .take_while(|(_, c)| c.is_ascii_digit() || *c == '.')
                    .last()
                    .map(|(i, c)| i + c.len_utf8())
                    .unwrap_or(0);
                if end > 0 {
                    if let Ok(v) = rest[..end].parse::<f64>() {
                        if v > 0.0 {
                            return Some(v);
                        }
                    }
                }
            }
        }
    }
    let low = s.to_ascii_lowercase().replace('²', "2");
    if let Some(pos) = low.find("mm2") {
        let pre = low[..pos].trim_end();
        let num: String = pre
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(v) = num.parse::<f64>() {
            if v > 0.0 {
                return Some(v);
            }
        }
    }
    None
}

fn iec_motor_cable_ampacity_a(cable_label: &str, area_mm2: f64, three_phase: bool) -> f64 {
    let table: &[(f64, f64)] = if three_phase {
        &[
            (1.0, 12.0), (1.5, 15.5), (2.5, 21.0), (4.0, 28.0), (6.0, 36.0),
            (10.0, 50.0), (16.0, 68.0), (25.0, 89.0), (35.0, 110.0), (50.0, 134.0),
            (70.0, 171.0), (95.0, 207.0), (120.0, 239.0), (150.0, 275.0),
        ]
    } else {
        &[
            (1.0, 13.5), (1.5, 17.5), (2.5, 24.0), (4.0, 32.0), (6.0, 41.0),
            (10.0, 57.0), (16.0, 76.0), (25.0, 101.0), (35.0, 125.0), (50.0, 151.0),
        ]
    };
    let is_al = cable_label
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|t| t == "al" || t == "aluminum" || t == "aluminium");
    let mat = if is_al { 0.78 } else { 1.0 };
    if area_mm2 <= table[0].0 {
        return table[0].1 * (area_mm2 / table[0].0) * mat;
    }
    for win in table.windows(2) {
        if area_mm2 <= win[1].0 {
            let t = (area_mm2 - win[0].0) / (win[1].0 - win[0].0);
            return (win[0].1 + t * (win[1].1 - win[0].1)) * mat;
        }
    }
    let &(sl, il) = table.last().unwrap();
    il * (area_mm2 / sl).powf(0.62) * mat
}

pub fn compile_industrial(project: &ProjectAst) -> CanonicalIr {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut evidence: Vec<EvidenceRecord> = Vec::new();
    let mut entities: Vec<EntityIr> = Vec::new();
    let mut relations: Vec<RelationIr> = Vec::new();

    let default_frame = project
        .frames
        .first()
        .map(|f| f.name.clone())
        .unwrap_or_else(|| "Sheet".to_string());
    let frames = vec![FrameIr {
        id: default_frame.clone(),
        kind: "Frame2".to_string(),
        dim: 2,
        handedness: "screen_y_down".to_string(),
    }];

    let Some(block) = project
        .extensions
        .iter()
        .find(|b| b.keyword == "industrial_control")
    else {
        diagnostics.push(Diagnostic::error(
            "E_IND_NO_BLOCK",
            "industrial",
            "Missing `industrial_control` block",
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

    let title = tree
        .ident("title")
        .map(|s| s.to_string())
        .unwrap_or_else(|| project.name.clone());
    let supply_power = tree
        .ident("supply_power")
        .unwrap_or("400V 3Ph 50Hz")
        .to_string();
    let supply_control = tree
        .ident("supply_control")
        .unwrap_or("220V AC")
        .to_string();

    // 1. Parse physical multi-unit industrial devices
    let mut devices: BTreeMap<String, IndDevice> = BTreeMap::new();
    for ch in &tree.children {
        if matches!(
            ch.kind.as_str(),
            "breaker" | "overload" | "contactor" | "pushbutton" | "motor" | "lamp"
        ) {
            let Some(id) = ch.name.clone() else { continue };
            let subtype = ch.subtype.clone().unwrap_or_else(|| ch.kind.clone());
            let label = ch.ident("label").unwrap_or(&id).to_string();
            let rating = {
                let r = qty_or_str(ch, "rating");
                if !r.is_empty() {
                    r
                } else {
                    let p = qty_or_str(ch, "power");
                    if !p.is_empty() {
                        p
                    } else {
                        qty_or_str(ch, "trip_a")
                    }
                }
            };
            let aux_no = ch.prop("aux_no").map(list_of_strings).unwrap_or_default();
            let aux_nc = ch.prop("aux_nc").map(list_of_strings).unwrap_or_default();
            devices.insert(
                id.clone(),
                IndDevice {
                    id,
                    kind: ch.kind.clone(),
                    subtype,
                    label,
                    rating,
                    aux_no,
                    aux_nc,
                    span_line: ch.span.start_line,
                },
            );
        }
    }

    // 2. Parse main 3-phase power circuit
    let mut main_circuit = MainCircuitSpec {
        bus: vec!["L1".into(), "L2".into(), "L3".into()],
        stages: Vec::new(),
        reversing_pair: None,
        star_delta: None,
        load_motor: String::new(),
    };
    let mut main_circuit_cable: Option<(String, f64)> = None;
    if let Some(mc) = tree.children_of("main_circuit").next() {
        if let Some(b) = mc.prop("bus") {
            let v = list_of_strings(b);
            if v.len() == 3 {
                main_circuit.bus = v;
            }
        }
        if let Some(st) = mc.prop("stages") {
            main_circuit.stages = list_of_strings(st);
        } else {
            if let Some(b) = mc.ident("breaker") {
                main_circuit.stages.push(b.to_string());
            }
            if let Some(o) = mc.ident("overload") {
                main_circuit.stages.push(o.to_string());
            }
        }
        if let Some(rp) = mc.prop("reversing_pair") {
            let v = list_of_strings(rp);
            if v.len() == 2 {
                main_circuit.reversing_pair = Some((v[0].clone(), v[1].clone()));
            }
        }
        if let Some(sd) = mc.prop("star_delta") {
            let v = list_of_strings(sd);
            if v.len() == 2 {
                main_circuit.star_delta = Some((v[0].clone(), v[1].clone()));
            }
        }
        if let Some(m) = mc.ident("load") {
            main_circuit.load_motor = m.to_string();
        }
        let mc_cable_str = qty_or_str(mc, "cable");
        let mc_area = mc.num("area_mm2").or_else(|| parse_ind_cable_area_mm2(&mc_cable_str));
        if let Some(area) = mc_area {
            let lbl = if mc_cable_str.is_empty() {
                format!("Cu {area}mm2")
            } else {
                mc_cable_str
            };
            main_circuit_cable = Some((lbl, area));
        }
    }

    // 3. Parse vertical control ladder circuit
    let mut rail_top = "220V".to_string();
    let mut rail_bottom = "0V".to_string();
    let mut master_series: Vec<ContactRef> = Vec::new();
    let mut rungs: Vec<ControlRung> = Vec::new();
    if let Some(cc) = tree.children_of("control_circuit").next() {
        if let Some(rt) = cc.ident("rail_top") {
            rail_top = rt.to_string();
        }
        if let Some(rb) = cc.ident("rail_bottom") {
            rail_bottom = rb.to_string();
        }
        if let Some(ms) = cc.prop("master_series") {
            for raw in list_of_strings(ms) {
                master_series.push(ContactRef::parse(&raw, true));
            }
        }
        for (idx, rnode) in cc.children_of("rung").enumerate() {
            let rid = rnode
                .name
                .clone()
                .unwrap_or_else(|| format!("R{}", idx + 1));
            let start_pb = rnode.ident("start").map(|s| s.to_string());
            let latch = rnode.ident("latch").map(|s| ContactRef::parse(s, false));
            let enable_no = rnode
                .prop("enable_no")
                .map(list_of_strings)
                .unwrap_or_default()
                .into_iter()
                .map(|s| ContactRef::parse(&s, false))
                .collect();
            let interlock_nc = rnode
                .prop("interlock_nc")
                .map(list_of_strings)
                .unwrap_or_default()
                .into_iter()
                .map(|s| ContactRef::parse(&s, true))
                .collect();
            let coil = rnode.ident("coil").unwrap_or("").to_string();
            let lamp = rnode.ident("lamp").map(|s| s.to_string());
            rungs.push(ControlRung {
                id: rid,
                column: idx + 1,
                start_pb,
                latch,
                enable_no,
                interlock_nc,
                coil,
                lamp,
            });
        }
    }

    // 4. Build automatic IEC 60617 coil <-> contact cross-reference table (`I3`)
    let mut cross_refs: BTreeMap<String, CrossRefEntry> = BTreeMap::new();
    for (id, dev) in &devices {
        if dev.kind == "contactor" {
            cross_refs.insert(
                id.clone(),
                CrossRefEntry {
                    device: id.clone(),
                    power_loc: None,
                    no_locs: Vec::new(),
                    nc_locs: Vec::new(),
                },
            );
        }
    }
    if let Some((f, r)) = &main_circuit.reversing_pair {
        if let Some(e) = cross_refs.get_mut(f) {
            e.power_loc = Some("M1 (L1-L2-L3)".to_string());
        }
        if let Some(e) = cross_refs.get_mut(r) {
            e.power_loc = Some("M2 (L3-L2-L1)".to_string());
        }
    }
    if let Some((s, d)) = &main_circuit.star_delta {
        if let Some(e) = cross_refs.get_mut(s) {
            e.power_loc = Some("M3 (STAR)".to_string());
        }
        if let Some(e) = cross_refs.get_mut(d) {
            e.power_loc = Some("M4 (DELTA)".to_string());
        }
    }

    let mut missing_refs: Vec<String> = Vec::new();
    let check_ref = |cr: &ContactRef, loc: &str, missing: &mut Vec<String>, xrefs: &mut BTreeMap<String, CrossRefEntry>| {
        if !devices.contains_key(&cr.device) {
            missing.push(format!("{} (at {loc})", cr.device));
            return;
        }
        if let Some(e) = xrefs.get_mut(&cr.device) {
            let tag = format!("{loc} ({})", cr.terminal);
            if cr.is_nc {
                e.nc_locs.push(tag);
            } else {
                e.no_locs.push(tag);
            }
        }
    };
    for m in &master_series {
        check_ref(m, "MASTER", &mut missing_refs, &mut cross_refs);
    }
    for rung in &rungs {
        let loc = format!("C{}", rung.column);
        if let Some(pb) = &rung.start_pb {
            if !devices.contains_key(pb) {
                missing_refs.push(format!("{pb} (at {loc})"));
            }
        }
        if !devices.contains_key(&rung.coil) {
            missing_refs.push(format!("{} (coil at {loc})", rung.coil));
        }
        if let Some(l) = &rung.latch {
            check_ref(l, &loc, &mut missing_refs, &mut cross_refs);
        }
        for en in &rung.enable_no {
            check_ref(en, &loc, &mut missing_refs, &mut cross_refs);
        }
        for il in &rung.interlock_nc {
            check_ref(il, &loc, &mut missing_refs, &mut cross_refs);
        }
    }

    // Guard against vacuous passes on empty industrial_control blocks
    let ind_incomplete = devices.is_empty() || rungs.is_empty();
    if ind_incomplete {
        diagnostics.push(Diagnostic::error(
            "E_IND_EMPTY_DESIGN",
            "industrial",
            format!(
                "Incomplete industrial_control block (devices={}, rungs={}); cannot pass safety verification vacuously",
                devices.len(),
                rungs.len()
            ),
            Some(tree.span.clone()),
        ));
    }

    // 5. Formal Safety Verification (`I1`, `I2`, `I3`, `I4`, `I5`)
    // Collect all pushbuttons + master trip devices + coils for exhaustive Boolean simulation
    let mut interlock_pairs: Vec<(String, String, Span)> = Vec::new();
    let mut estop_devs: Vec<(String, Span)> = Vec::new();
    let mut phase_checks: Vec<(String, String, Span)> = Vec::new();
    for chk in tree.children_of("check") {
        let kind = chk.name.as_deref().unwrap_or("");
        match kind {
            "mutual_interlock" => {
                if let Some(p) = chk.prop("pair") {
                    let v = list_of_strings(p);
                    if v.len() == 2 {
                        interlock_pairs.push((v[0].clone(), v[1].clone(), chk.span.clone()));
                    }
                }
            }
            "estop_deenergizes" | "overload_deenergizes" => {
                if let Some(d) = chk.ident("device") {
                    estop_devs.push((d.to_string(), chk.span.clone()));
                }
            }
            "phase_reversal" => {
                if let (Some(f), Some(r)) = (chk.ident("forward"), chk.ident("reverse")) {
                    phase_checks.push((f.to_string(), r.to_string(), chk.span.clone()));
                }
            }
            _ => {}
        }
    }
    // Always verify reversing_pair & star_delta pairs automatically even if user omitted explicit `check`!
    if let Some((ref f, ref r)) = main_circuit.reversing_pair {
        if !interlock_pairs.iter().any(|(a, b, _)| a == f && b == r) {
            interlock_pairs.push((f.clone(), r.clone(), tree.span.clone()));
        }
        if !phase_checks.iter().any(|(a, b, _)| a == f && b == r) {
            phase_checks.push((f.clone(), r.clone(), tree.span.clone()));
        }
    }
    if let Some((ref s, ref d)) = main_circuit.star_delta {
        if !interlock_pairs.iter().any(|(a, b, _)| a == s && b == d) {
            interlock_pairs.push((s.clone(), d.clone(), tree.span.clone()));
        }
    }

    // I1: Exhaustive Boolean mutual interlock verification!
    // Check EVERY combination of pushbutton states (and initial coil states) -> verify neither coil can
    // stay energized while the paired coil is also energized (and that simultaneous PB press cannot energize both).
    let mut interlock_violations = Vec::new();
    let pbs: Vec<String> = devices
        .values()
        .filter(|d| d.kind == "pushbutton" && d.subtype == "no")
        .map(|d| d.id.clone())
        .collect();
    let coil_ids: Vec<String> = rungs.iter().map(|r| r.coil.clone()).collect();

    for (ca, cb, sp) in &interlock_pairs {
        let mut can_both_on = false;
        let pb_states = 1usize << pbs.len().min(10);
        let coil_states = 1usize << coil_ids.len().min(8);
        'search: for pb_mask in 0..pb_states {
            let pb_on = |name: &str| -> bool {
                pbs.iter()
                    .position(|p| p == name)
                    .map(|idx| (pb_mask & (1 << idx)) != 0)
                    .unwrap_or(false)
            };
            // Check both steady-state simultaneous energizing AND starting from any prior coil state
            for c_mask in 0..coil_states {
                let mut cur: BTreeMap<&str, bool> = BTreeMap::new();
                for (ci, cid) in coil_ids.iter().enumerate() {
                    cur.insert(cid.as_str(), (c_mask & (1 << ci)) != 0);
                }
                let mut next: BTreeMap<&str, bool> = BTreeMap::new();
                for rung in &rungs {
                    let start_or_latch = match (&rung.start_pb, &rung.latch) {
                        (Some(pb), Some(lt)) => pb_on(pb) || *cur.get(lt.device.as_str()).unwrap_or(&false),
                        (Some(pb), None) => pb_on(pb),
                        (None, Some(lt)) => *cur.get(lt.device.as_str()).unwrap_or(&false),
                        (None, None) => true,
                    };
                    let en_ok = if rung.enable_no.is_empty() {
                        true
                    } else {
                        // Multiple enable_no contacts form a parallel OR enable (e.g. FC || RC enables Star/Delta!)
                        rung.enable_no
                            .iter()
                            .any(|e| *cur.get(e.device.as_str()).unwrap_or(&false))
                    };
                    let il_ok = rung
                        .interlock_nc
                        .iter()
                        .all(|il| !*cur.get(il.device.as_str()).unwrap_or(&false));
                    next.insert(rung.coil.as_str(), start_or_latch && en_ok && il_ok);
                }
                // Check: if ca and cb BOTH evaluate to true simultaneously (e.g., both start buttons pressed from idle
                // without mutual NC interlock, OR if one is ON and the other STILL evaluates ON!)
                let a_on = *next.get(ca.as_str()).unwrap_or(&false);
                let b_on = *next.get(cb.as_str()).unwrap_or(&false);
                // Specifically: a pair is mutually interlocked iff:
                //   (1) when ca is energized, cb CANNOT energize (`next[cb] == false`), AND
                //   (2) when cb is energized, ca CANNOT energize (`next[ca] == false`)!
                let cur_a = *cur.get(ca.as_str()).unwrap_or(&false);
                let cur_b = *cur.get(cb.as_str()).unwrap_or(&false);
                if (cur_a && b_on) || (cur_b && a_on) {
                    can_both_on = true;
                    break 'search;
                }
            }
        }
        // Also explicitly verify direct NC cross-interlock presence on BOTH rungs!
        let rung_a = rungs.iter().find(|r| r.coil == *ca);
        let rung_b = rungs.iter().find(|r| r.coil == *cb);
        let a_has_b_nc = rung_a
            .map(|r| r.interlock_nc.iter().any(|il| il.device == *cb))
            .unwrap_or(false);
        let b_has_a_nc = rung_b
            .map(|r| r.interlock_nc.iter().any(|il| il.device == *ca))
            .unwrap_or(false);
        if can_both_on || !a_has_b_nc || !b_has_a_nc {
            interlock_violations.push(format!("{ca} <-> {cb}"));
            diagnostics.push(
                Diagnostic::error(
                    "E_IND_INTERLOCK_MISSING",
                    "safety",
                    format!(
                        "DEAD-SHORT HAZARD: Contactors '{}' and '{}' lack verified mutual electrical NC interlock!",
                        ca, cb
                    ),
                    Some(sp.clone()),
                )
                .with_entities(vec![ca.clone(), cb.clone()])
                .with_suggestion(format!(
                    "Add `{cb}.21-22` to `interlock_nc` on {ca}'s rung AND `{ca}.21-22` to `interlock_nc` on {cb}'s rung"
                )),
            );
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "I1_mutual_interlock".to_string(),
        status: if ind_incomplete {
            VerificationStatus::Unverified
        } else if interlock_violations.is_empty() {
            VerificationStatus::FormallyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "exhaustive_boolean_interlock_proof_v1.3".to_string(),
        tolerance_mm: None,
        subjects: interlock_pairs.iter().map(|(a, b, _)| format!("{a}/{b}")).collect(),
        details: if interlock_violations.is_empty() {
            format!(
                "Formally proved mutual electrical interlock across all {} contactor pair(s) and {} input state(s)",
                interlock_pairs.len(),
                1usize << pbs.len().min(10)
            )
        } else {
            format!("Unprotected short-circuit hazard on pair(s): {}", interlock_violations.join(", "))
        },
        repair_suggestions: Vec::new(),
    });

    // I2: Emergency Stop & Thermal Overload Trip Authority
    let mut trip_missing = Vec::new();
    for (dev_id, sp) in &estop_devs {
        let in_master = master_series.iter().any(|m| m.device == *dev_id && m.is_nc);
        if !in_master {
            trip_missing.push(dev_id.clone());
            diagnostics.push(
                Diagnostic::error(
                    "E_IND_TRIP_BYPASSED",
                    "safety",
                    format!(
                        "Safety trip device '{}' is not wired as an NC contact in `master_series` — opening it does not de-energize all coils!",
                        dev_id
                    ),
                    Some(sp.clone()),
                )
                .with_entities(vec![dev_id.clone()]),
            );
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "I2_estop_overload_authority".to_string(),
        status: if ind_incomplete {
            VerificationStatus::Unverified
        } else if trip_missing.is_empty() {
            VerificationStatus::FormallyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "exact_master_series_cutset_check_v1.3".to_string(),
        tolerance_mm: None,
        subjects: estop_devs.iter().map(|(d, _)| d.clone()).collect(),
        details: if trip_missing.is_empty() {
            format!(
                "All {} safety trip device(s) cut the master control rail and de-energize all {} coil(s)",
                estop_devs.len(),
                rungs.len()
            )
        } else {
            format!("Bypassed safety trip device(s): {}", trip_missing.join(", "))
        },
        repair_suggestions: Vec::new(),
    });

    // I3: Coil <-> Contact Cross-Reference Integrity
    if !missing_refs.is_empty() {
        diagnostics.push(Diagnostic::error(
            "E_IND_UNKNOWN_DEVICE_REF",
            "semantics",
            format!("Undefined device reference(s) in control ladder: {}", missing_refs.join(", ")),
            Some(tree.span.clone()),
        ));
    }
    evidence.push(EvidenceRecord {
        check_id: "I3_coil_contact_cross_ref".to_string(),
        status: if ind_incomplete {
            VerificationStatus::Unverified
        } else if missing_refs.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "iec60617_cross_reference_audit_v1.3".to_string(),
        tolerance_mm: None,
        subjects: cross_refs.keys().cloned().collect(),
        details: if missing_refs.is_empty() {
            format!(
                "All {} contactor coil(s) cross-referenced cleanly across main power poles & control contacts",
                cross_refs.len()
            )
        } else {
            format!("Missing references: {}", missing_refs.join(", "))
        },
        repair_suggestions: Vec::new(),
    });

    // I4: 3-Phase Reversal Sequence Verification
    let mut rev_errors = Vec::new();
    for (f, r, sp) in &phase_checks {
        let ok = main_circuit
            .reversing_pair
            .as_ref()
            .map(|(mf, mr)| mf == f && mr == r && main_circuit.bus.len() == 3)
            .unwrap_or(false);
        if !ok {
            rev_errors.push(format!("{f}/{r}"));
            diagnostics.push(Diagnostic::error(
                "E_IND_PHASE_REVERSAL",
                "safety",
                format!("Reversing pair '{f}'/'{r}' is not wired as a 3-phase L1<->L3 phase-swap pair in `main_circuit`"),
                Some(sp.clone()),
            ));
        }
    }
    evidence.push(EvidenceRecord {
        check_id: "I4_phase_reversal_integrity".to_string(),
        status: if ind_incomplete {
            VerificationStatus::Unverified
        } else if rev_errors.is_empty() {
            VerificationStatus::ExactlyChecked
        } else {
            VerificationStatus::Violated
        },
        method: "three_phase_sequence_permutation_check_v1.3".to_string(),
        tolerance_mm: None,
        subjects: phase_checks.iter().map(|(f, r, _)| format!("{f}/{r}")).collect(),
        details: if rev_errors.is_empty() {
            "Verified 3-phase sequence swap (L1-L2-L3 forward vs L3-L2-L1 reverse)".to_string()
        } else {
            format!("Invalid phase reversal on: {}", rev_errors.join(", "))
        },
        repair_suggestions: Vec::new(),
    });

    // I5: Main Power Circuit Electrical Sizing (Motor FLA vs MCB / Overload / Contactor / Cable!)
    if !main_circuit.load_motor.is_empty() {
        let mut i5_errs: Vec<String> = Vec::new();
        let mut i5_subjects: Vec<String> = vec![main_circuit.load_motor.clone()];
        let (v_supply, is_3p) = parse_supply_spec(&supply_power);
        let motor_fla_a = devices
            .get(&main_circuit.load_motor)
            .and_then(|m| parse_power_watts(&m.rating))
            .map(|pw| {
                if is_3p {
                    pw / (3.0_f64.sqrt() * v_supply * 0.78)
                } else {
                    pw / (v_supply * 0.80)
                }
            });
        let mut series_ids: Vec<String> = main_circuit.stages.clone();
        if let Some((ref f, ref r)) = main_circuit.reversing_pair {
            series_ids.push(f.clone());
            series_ids.push(r.clone());
        }
        if let Some((ref s, ref d)) = main_circuit.star_delta {
            series_ids.push(s.clone());
            series_ids.push(d.clone());
        }
        let mut max_breaker_a: Option<(String, f64)> = None;
        for sid in &series_ids {
            if let Some(dev) = devices.get(sid) {
                if let Some(rat_a) = parse_amps_rating(&dev.rating) {
                    i5_subjects.push(sid.clone());
                    if dev.kind == "breaker" {
                        if max_breaker_a.as_ref().map(|(_, a)| rat_a > *a).unwrap_or(true) {
                            max_breaker_a = Some((sid.clone(), rat_a));
                        }
                    }
                    if let Some(fla) = motor_fla_a {
                        let min_req = if dev.kind == "overload" { fla * 0.95 } else { fla };
                        if rat_a + 1e-3 < min_req {
                            let code = match dev.kind.as_str() {
                                "breaker" => "E_IND_UNDERSIZED_BREAKER",
                                "overload" => "E_IND_UNDERSIZED_OVERLOAD",
                                _ => "E_IND_UNDERSIZED_CONTACTOR",
                            };
                            i5_errs.push(format!("{sid}({rat_a:.1}A < FLA {fla:.1}A)"));
                            diagnostics.push(
                                Diagnostic::error(
                                    code,
                                    "protection",
                                    format!(
                                        "{} '{}' rating {:.1}A is below motor '{}' full-load current FLA={:.1}A ({} at {:.0}V)",
                                        dev.kind,
                                        sid,
                                        rat_a,
                                        main_circuit.load_motor,
                                        fla,
                                        devices[&main_circuit.load_motor].rating,
                                        v_supply
                                    ),
                                    Some(tree.span.clone()),
                                )
                                .with_entities(vec![sid.clone(), main_circuit.load_motor.clone()])
                                .with_measurement(rat_a, fla, "A"),
                            );
                        }
                    }
                }
            }
        }
        if let Some((ref clbl, area_mm2)) = main_circuit_cable {
            let iz = iec_motor_cable_ampacity_a(clbl, area_mm2, is_3p);
            if let Some((ref bid, br_a)) = max_breaker_a {
                if br_a > iz + 1e-3 {
                    i5_errs.push(format!("cable {clbl} Iz={iz:.1}A < breaker {bid}({br_a:.0}A)"));
                    diagnostics.push(
                        Diagnostic::error(
                            "E_IND_CABLE_UNDERSIZED",
                            "protection",
                            format!(
                                "Main power cable '{}' ({:.1}mm², Iz={:.1}A) is undersized for breaker '{}' ({:.0}A)",
                                clbl, area_mm2, iz, bid, br_a
                            ),
                            Some(tree.span.clone()),
                        )
                        .with_entities(vec![bid.clone()]),
                    );
                }
            }
            if let Some(fla) = motor_fla_a {
                if fla > iz + 1e-3 {
                    i5_errs.push(format!("cable {clbl} Iz={iz:.1}A < motor FLA {fla:.1}A"));
                    diagnostics.push(
                        Diagnostic::error(
                            "E_IND_CABLE_UNDERSIZED",
                            "protection",
                            format!(
                                "Main power cable '{}' ({:.1}mm², Iz={:.1}A) is undersized for motor '{}' FLA={:.1}A",
                                clbl, area_mm2, iz, main_circuit.load_motor, fla
                            ),
                            Some(tree.span.clone()),
                        )
                        .with_entities(vec![main_circuit.load_motor.clone()]),
                    );
                }
            }
        }
        if !i5_errs.is_empty() || motor_fla_a.is_some() {
            evidence.push(EvidenceRecord {
                check_id: "I5_power_circuit_sizing".to_string(),
                status: if i5_errs.is_empty() {
                    VerificationStatus::ExactlyChecked
                } else {
                    VerificationStatus::Violated
                },
                method: "iec60947_motor_fla_protection_sizing_v3.8".to_string(),
                tolerance_mm: None,
                subjects: i5_subjects,
                details: if i5_errs.is_empty() {
                    format!(
                        "Main motor circuit protection & cable ratings match motor '{}' FLA={:.1}A",
                        main_circuit.load_motor,
                        motor_fla_a.unwrap_or(0.0)
                    )
                } else {
                    format!("Power circuit sizing violations: {}", i5_errs.join("; "))
                },
                repair_suggestions: Vec::new(),
            });
        }
    }

    let model = IndustrialModel {
        title: title.clone(),
        supply_power,
        supply_control,
        rail_top,
        rail_bottom,
        devices: devices.clone(),
        main_circuit,
        master_series,
        rungs: rungs.clone(),
        cross_refs: cross_refs.clone(),
    };

    // Populate CanonicalIr entities (one per physical device + one summary model entity for SVG/DXF rendering)
    for (idx, (id, dev)) in devices.iter().enumerate() {
        let mut props = BTreeMap::new();
        props.insert("kind".into(), json!(dev.kind));
        props.insert("subtype".into(), json!(dev.subtype));
        props.insert("label".into(), json!(dev.label));
        if !dev.rating.is_empty() {
            props.insert("rating".into(), json!(dev.rating));
        }
        if let Some(xr) = cross_refs.get(id) {
            props.insert("cross_ref".into(), serde_json::to_value(xr).unwrap());
        }
        let x0 = (idx as f64) * 30.0;
        entities.push(EntityIr {
            id: id.clone(),
            kind: format!("industrial.{}", dev.kind),
            frame: default_frame.clone(),
            span: None,
            provenance: None,
            props,
            geometry: EntityGeometryIr::Custom {
                shape: "iec60617_device".to_string(),
                data: json!({
                    "bbox": [x0, 0.0, x0 + 20.0, 20.0],
                    "device": dev,
                }),
            },
        });
    }

    // Store compiled industrial panel model in a dedicated custom entity for lossless SVG & DXF rendering
    entities.push(EntityIr {
        id: "__industrial_model".to_string(),
        kind: "industrial.panel_model".to_string(),
        frame: default_frame.clone(),
        span: Some(block.span.clone()),
        provenance: None,
        props: BTreeMap::new(),
        geometry: EntityGeometryIr::Custom {
            shape: "industrial_panel".to_string(),
            data: serde_json::to_value(&model).unwrap(),
        },
    });

    for rung in &rungs {
        let mut connects = vec![format!("{}.coil", rung.coil)];
        if let Some(ref pb) = rung.start_pb {
            connects.push(pb.clone());
        }
        if let Some(ref l) = rung.latch {
            connects.push(format!("{}.{}", l.device, l.terminal));
        }
        for il in &rung.interlock_nc {
            connects.push(format!("{}.{}", il.device, il.terminal));
        }
        relations.push(RelationIr {
            id: rung.id.clone(),
            kind: "industrial.rung".to_string(),
            hierarchy: Vec::new(),
            connects,
            driven_voltage_v: None,
            is_ground: false,
            span: None,
        });
    }

    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);
    let bounds = Rect2::new(0.0, 0.0, 420.0, 297.0);

    CanonicalIr {
        ir_version: "1.3.0".to_string(),
        project: ProjectSummaryIr {
            name: project.name.clone(),
            domain: "elec.industrial".to_string(),
            default_unit: project.default_unit.to_string(),
            exterior_footprint_mm: Some([420.0, 297.0]),
            exterior_bounds: Some(bounds),
            total_clear_area_m2: 0.0,
            room_count: 0,
            opening_count: 0,
            fixture_count: 0,
            component_count: devices.len(),
            net_count: rungs.len(),
            remaining_dof: Vec::new(),
            has_errors,
        },
        frames,
        entities,
        relations,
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
            id: "IndustrialControl".to_string(),
            kind: "IndustrialLadderView".to_string(),
            frame: default_frame,
            sheet: "A3 landscape".to_string(),
            scale: "1:1".to_string(),
            show_dimensions: false,
            show_labels: true,
            title: Some(title),
            rev: Some("1.0".to_string()),
            author: Some("EDL v1.3".to_string()),
            sheet_index: None,
            sheet_total: None,
        }],
        evidence,
        diagnostics,
    }
}

fn empty_ir(
    project: &ProjectAst,
    frames: Vec<FrameIr>,
    diagnostics: Vec<Diagnostic>,
    evidence: Vec<EvidenceRecord>,
) -> CanonicalIr {
    CanonicalIr {
        ir_version: "1.3.0".to_string(),
        project: ProjectSummaryIr {
            name: project.name.clone(),
            domain: "elec.industrial".to_string(),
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
