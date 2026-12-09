//! Pure-Rust AutoCAD ASCII DXF (R12–R2018+) Lossless Ingestion, Semantic Lifter & Surgical Patcher (v3.7.0).
//!
//! Enables the full engineering iteration loop on REAL human-authored AutoCAD drawings:
//!   1. `inspect_dxf`  — Token-efficient AI inventory of layers, blocks, `ATTRIB` tables, closed polygons & text.
//!   2. `lift_dxf`     — Semantic lifting into compact, verifiable `.edl` + lossless `.dxf.lock.json` + editable `dxf_map.json`.
//!   3. `patch_dxf`    — Non-destructive surgical patch-back by AutoCAD Entity Handle (`code 5`) + `EDL_REDLINE_REV`
//!                       revision clouds + Markdown Engineering Change Notice (ECN), preserving 100% of untouched drafting.

use crate::core::ir::{CanonicalIr, EntityGeometryIr, VerificationStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as FmtWrite;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

// ============================================================================
// 1. Lossless DXF Document Representation (with Exact Line Ranges & Handles)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfAttrib {
    pub tag: String,
    pub value: String,
    /// Exact 0-based line index of the `value` line (following group code `1`) in the source DXF.
    pub value_line: usize,
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DxfGeom {
    Line {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    Polyline {
        points: Vec<[f64; 2]>,
        closed: bool,
    },
    Circle {
        cx: f64,
        cy: f64,
        r: f64,
    },
    Arc {
        cx: f64,
        cy: f64,
        r: f64,
        start_deg: f64,
        end_deg: f64,
    },
    Insert {
        block: String,
        x: f64,
        y: f64,
        sx: f64,
        sy: f64,
        rot_deg: f64,
        attribs: Vec<DxfAttrib>,
    },
    Text {
        x: f64,
        y: f64,
        height: f64,
        text: String,
        value_line: usize,
    },
    Point {
        x: f64,
        y: f64,
    },
    Other {
        raw_type: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfEntity {
    pub handle: String,
    pub synthetic_handle: bool,
    pub entity_type: String,
    pub layer: String,
    /// Exact 0-based line range `[start_line, end_line)` in the original DXF text.
    pub start_line: usize,
    pub end_line: usize,
    pub geom: DxfGeom,
}

impl DxfEntity {
    pub fn bbox(&self) -> Option<[f64; 4]> {
        match &self.geom {
            DxfGeom::Line { x0, y0, x1, y1 } => {
                Some([x0.min(*x1), y0.min(*y1), x0.max(*x1), y0.max(*y1)])
            }
            DxfGeom::Polyline { points, .. } => {
                if points.is_empty() {
                    return None;
                }
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for p in points {
                    min_x = min_x.min(p[0]);
                    min_y = min_y.min(p[1]);
                    max_x = max_x.max(p[0]);
                    max_y = max_y.max(p[1]);
                }
                Some([min_x, min_y, max_x, max_y])
            }
            DxfGeom::Circle { cx, cy, r } | DxfGeom::Arc { cx, cy, r, .. } => {
                Some([cx - r, cy - r, cx + r, cy + r])
            }
            DxfGeom::Insert { x, y, .. }
            | DxfGeom::Text { x, y, .. }
            | DxfGeom::Point { x, y } => Some([*x, *y, *x, *y]),
            DxfGeom::Other { .. } => None,
        }
    }

    pub fn center(&self) -> Option<[f64; 2]> {
        self.bbox()
            .map(|b| [0.5 * (b[0] + b[2]), 0.5 * (b[1] + b[3])])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfLayerInfo {
    pub name: String,
    pub color: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfDocument {
    pub acad_ver: String,
    pub insunits: i32,
    pub units_name: String,
    pub units_to_mm: f64,
    pub layers: Vec<DxfLayerInfo>,
    pub entities: Vec<DxfEntity>,
    /// Line index of `0 / ENDSEC` closing the `ENTITIES` section.
    pub entities_endsec_line: Option<usize>,
    /// Line index of `0 / ENDTAB` closing the `LAYER` table.
    pub layer_endtab_line: Option<usize>,
}

/// Resolve a `.dxf` or `.dwg` path into a readable ASCII `.dxf` file path.
/// If `.dwg` is passed, attempts `dwg2dxf` (LibreDWG) or `ODAFileConverter` automatically.
pub fn resolve_dxf_input(input: &Path) -> Result<PathBuf, String> {
    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "dxf" {
        return Ok(input.to_path_buf());
    }
    if ext == "dwg" {
        let tmp_dxf = std::env::temp_dir().join(format!(
            "{}_edl_converted.dxf",
            input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("drawing")
        ));
        if let Ok(status) = Command::new("dwg2dxf")
            .arg("-y")
            .arg("-o")
            .arg(&tmp_dxf)
            .arg(input)
            .status()
        {
            if status.success() && tmp_dxf.is_file() {
                return Ok(tmp_dxf);
            }
        }
        return Err(format!(
            "Input '{}' is binary .dwg and `dwg2dxf` (LibreDWG) is not installed. \
             Install LibreDWG (`sudo apt install libredwg-tools`) or run AutoCAD `SAVEAS -> ASCII DXF` and pass the `.dxf` file.",
            input.display()
        ));
    }
    Ok(input.to_path_buf())
}

fn units_meta(insunits: i32) -> (&'static str, f64) {
    match insunits {
        1 => ("inches", 25.4),
        2 => ("feet", 304.8),
        4 => ("mm", 1.0),
        5 => ("cm", 10.0),
        6 => ("m", 1000.0),
        _ => ("mm", 1.0),
    }
}

/// Strip AutoCAD MTEXT formatting codes like `\P`, `{\fArial|b0;TEXT}` -> plain text.
pub fn clean_mtext(raw: &str) -> String {
    let mut s = raw.replace("\\P", " ").replace("\\~", " ");
    // Strip inline formatting escapes like \H1.5x; \C1; \fArial|b0;
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' || chars[i] == '}' {
            i += 1;
            continue;
        }
        if chars[i] == '\\' && i + 1 < chars.len() {
            let next = chars[i + 1];
            if matches!(next, 'f' | 'F' | 'H' | 'C' | 'W' | 'Q' | 'T' | 'A' | 'p') {
                i += 2;
                while i < chars.len() && chars[i] != ';' {
                    i += 1;
                }
                if i < chars.len() && chars[i] == ';' {
                    i += 1;
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    s = out.split_whitespace().collect::<Vec<_>>().join(" ");
    s
}

/// Parse an AutoCAD ASCII DXF string into a lossless [`DxfDocument`].
pub fn parse_dxf_document(text: &str) -> DxfDocument {
    let lines: Vec<&str> = text.lines().collect();
    // Build (code, value, code_line_idx, value_line_idx) pairs
    let mut pairs: Vec<(i32, &str, usize, usize)> = Vec::with_capacity(lines.len() / 2);
    let mut i = 0;
    while i + 1 < lines.len() {
        if let Ok(code) = lines[i].trim().parse::<i32>() {
            pairs.push((code, lines[i + 1].trim_end_matches('\r'), i, i + 1));
            i += 2;
        } else {
            i += 1;
        }
    }

    let mut acad_ver = "AC1009".to_string();
    let mut insunits = 4_i32;
    let mut layers: Vec<DxfLayerInfo> = Vec::new();
    let mut entities: Vec<DxfEntity> = Vec::new();
    let mut entities_endsec_line: Option<usize> = None;
    let mut layer_endtab_line: Option<usize> = None;

    let mut section = String::new();
    let mut p = 0;
    let mut synth_seq: usize = 1;

    while p < pairs.len() {
        let (code, val, c_line, _) = pairs[p];
        let val_t = val.trim();

        if code == 0 && val_t == "SECTION" {
            if p + 1 < pairs.len() && pairs[p + 1].0 == 2 {
                section = pairs[p + 1].1.trim().to_ascii_uppercase();
                p += 2;
                continue;
            }
        }
        if code == 0 && val_t == "ENDSEC" {
            if section == "ENTITIES" {
                entities_endsec_line = Some(c_line);
            }
            section.clear();
            p += 1;
            continue;
        }

        match section.as_str() {
            "HEADER" => {
                if code == 9 && val_t == "$ACADVER" && p + 1 < pairs.len() {
                    acad_ver = pairs[p + 1].1.trim().to_string();
                    p += 2;
                    continue;
                }
                if code == 9 && val_t == "$INSUNITS" && p + 1 < pairs.len() {
                    if let Ok(u) = pairs[p + 1].1.trim().parse::<i32>() {
                        insunits = u;
                    }
                    p += 2;
                    continue;
                }
                p += 1;
            }
            "TABLES" => {
                if code == 0 && val_t == "TABLE" && p + 1 < pairs.len() && pairs[p + 1].1.trim() == "LAYER" {
                    p += 2;
                    while p < pairs.len() {
                        let (tc, tv, tl, _) = pairs[p];
                        let tv_t = tv.trim();
                        if tc == 0 && tv_t == "ENDTAB" {
                            layer_endtab_line = Some(tl);
                            p += 1;
                            break;
                        }
                        if tc == 0 && tv_t == "LAYER" {
                            p += 1;
                            let mut lname = String::new();
                            let mut lcolor = 7_i32;
                            while p < pairs.len() && pairs[p].0 != 0 {
                                match pairs[p].0 {
                                    2 => lname = pairs[p].1.trim().to_string(),
                                    62 => lcolor = pairs[p].1.trim().parse().unwrap_or(7),
                                    _ => {}
                                }
                                p += 1;
                            }
                            if !lname.is_empty() {
                                layers.push(DxfLayerInfo { name: lname, color: lcolor });
                            }
                        } else {
                            p += 1;
                        }
                    }
                    continue;
                }
                p += 1;
            }
            "ENTITIES" => {
                if code != 0 {
                    p += 1;
                    continue;
                }
                let etype = val_t.to_ascii_uppercase();
                let start_line = c_line;
                p += 1;

                // Read primary entity group codes until next code 0
                let mut raw_groups: Vec<(i32, &str, usize)> = Vec::new();
                while p < pairs.len() && pairs[p].0 != 0 {
                    raw_groups.push((pairs[p].0, pairs[p].1, pairs[p].3));
                    p += 1;
                }
                let mut end_line = if p < pairs.len() { pairs[p].2 } else { lines.len() };

                let mut handle: Option<String> = None;
                let mut layer = "0".to_string();
                let mut has_attribs = false;
                for &(gc, gv, _) in &raw_groups {
                    match gc {
                        5 => handle = Some(gv.trim().to_string()),
                        8 => layer = gv.trim().to_string(),
                        66 => has_attribs = gv.trim() == "1",
                        _ => {}
                    }
                }
                let synthetic_handle = handle.is_none();
                let handle = handle.unwrap_or_else(|| {
                    let h = format!("EDL_H{:04X}", synth_seq);
                    synth_seq += 1;
                    h
                });

                let get_f = |target: i32| -> f64 {
                    raw_groups
                        .iter()
                        .find(|(c, _, _)| *c == target)
                        .and_then(|(_, v, _)| v.trim().parse::<f64>().ok())
                        .unwrap_or(0.0)
                };
                let get_i = |target: i32| -> i32 {
                    raw_groups
                        .iter()
                        .find(|(c, _, _)| *c == target)
                        .and_then(|(_, v, _)| v.trim().parse::<i32>().ok())
                        .unwrap_or(0)
                };
                let get_s = |target: i32| -> String {
                    raw_groups
                        .iter()
                        .find(|(c, _, _)| *c == target)
                        .map(|(_, v, _)| v.trim().to_string())
                        .unwrap_or_default()
                };

                let geom = match etype.as_str() {
                    "LINE" => DxfGeom::Line {
                        x0: get_f(10),
                        y0: get_f(20),
                        x1: get_f(11),
                        y1: get_f(21),
                    },
                    "LWPOLYLINE" => {
                        let closed = (get_i(70) & 1) != 0;
                        let mut pts: Vec<[f64; 2]> = Vec::new();
                        let mut cur_x: Option<f64> = None;
                        for &(gc, gv, _) in &raw_groups {
                            if gc == 10 {
                                if let Some(x) = cur_x.take() {
                                    pts.push([x, 0.0]);
                                }
                                cur_x = gv.trim().parse::<f64>().ok();
                            } else if gc == 20 {
                                if let (Some(x), Ok(y)) = (cur_x.take(), gv.trim().parse::<f64>()) {
                                    pts.push([x, y]);
                                }
                            }
                        }
                        DxfGeom::Polyline { points: pts, closed }
                    }
                    "POLYLINE" => {
                        let closed = (get_i(70) & 1) != 0;
                        let mut pts: Vec<[f64; 2]> = Vec::new();
                        while p < pairs.len() {
                            if pairs[p].0 == 0 && pairs[p].1.trim().eq_ignore_ascii_case("VERTEX") {
                                p += 1;
                                let (mut vx, mut vy) = (0.0, 0.0);
                                while p < pairs.len() && pairs[p].0 != 0 {
                                    match pairs[p].0 {
                                        10 => vx = pairs[p].1.trim().parse().unwrap_or(0.0),
                                        20 => vy = pairs[p].1.trim().parse().unwrap_or(0.0),
                                        _ => {}
                                    }
                                    p += 1;
                                }
                                pts.push([vx, vy]);
                            } else if pairs[p].0 == 0 && pairs[p].1.trim().eq_ignore_ascii_case("SEQEND") {
                                p += 1;
                                while p < pairs.len() && pairs[p].0 != 0 {
                                    p += 1;
                                }
                                end_line = if p < pairs.len() { pairs[p].2 } else { lines.len() };
                                break;
                            } else {
                                break;
                            }
                        }
                        DxfGeom::Polyline { points: pts, closed }
                    }
                    "CIRCLE" => DxfGeom::Circle {
                        cx: get_f(10),
                        cy: get_f(20),
                        r: get_f(40),
                    },
                    "ARC" => DxfGeom::Arc {
                        cx: get_f(10),
                        cy: get_f(20),
                        r: get_f(40),
                        start_deg: get_f(50),
                        end_deg: get_f(51),
                    },
                    "INSERT" => {
                        let block = get_s(2);
                        let x = get_f(10);
                        let y = get_f(20);
                        let sx = raw_groups.iter().find(|(c, _, _)| *c == 41).and_then(|(_, v, _)| v.trim().parse().ok()).unwrap_or(1.0);
                        let sy = raw_groups.iter().find(|(c, _, _)| *c == 42).and_then(|(_, v, _)| v.trim().parse().ok()).unwrap_or(1.0);
                        let rot_deg = get_f(50);
                        let mut attribs: Vec<DxfAttrib> = Vec::new();
                        if has_attribs {
                            while p < pairs.len() {
                                if pairs[p].0 == 0 && pairs[p].1.trim().eq_ignore_ascii_case("ATTRIB") {
                                    p += 1;
                                    let mut tag = String::new();
                                    let mut val_s = String::new();
                                    let mut val_line = 0_usize;
                                    let mut a_handle: Option<String> = None;
                                    while p < pairs.len() && pairs[p].0 != 0 {
                                        match pairs[p].0 {
                                            2 => tag = pairs[p].1.trim().to_string(),
                                            1 => {
                                                val_s = pairs[p].1.trim().to_string();
                                                val_line = pairs[p].3;
                                            }
                                            5 => a_handle = Some(pairs[p].1.trim().to_string()),
                                            _ => {}
                                        }
                                        p += 1;
                                    }
                                    if !tag.is_empty() {
                                        attribs.push(DxfAttrib {
                                            tag,
                                            value: val_s,
                                            value_line: val_line,
                                            handle: a_handle,
                                        });
                                    }
                                } else if pairs[p].0 == 0 && pairs[p].1.trim().eq_ignore_ascii_case("SEQEND") {
                                    p += 1;
                                    while p < pairs.len() && pairs[p].0 != 0 {
                                        p += 1;
                                    }
                                    end_line = if p < pairs.len() { pairs[p].2 } else { lines.len() };
                                    break;
                                } else {
                                    break;
                                }
                            }
                        }
                        DxfGeom::Insert {
                            block,
                            x,
                            y,
                            sx,
                            sy,
                            rot_deg,
                            attribs,
                        }
                    }
                    "TEXT" | "MTEXT" => {
                        let mut full = String::new();
                        let mut val_line = start_line;
                        for &(gc, gv, vl) in &raw_groups {
                            if gc == 3 {
                                full.push_str(gv);
                            } else if gc == 1 {
                                full.push_str(gv);
                                val_line = vl;
                            }
                        }
                        let cleaned = if etype == "MTEXT" {
                            clean_mtext(&full)
                        } else {
                            full.trim().to_string()
                        };
                        DxfGeom::Text {
                            x: get_f(10),
                            y: get_f(20),
                            height: get_f(40),
                            text: cleaned,
                            value_line: val_line,
                        }
                    }
                    "POINT" => DxfGeom::Point {
                        x: get_f(10),
                        y: get_f(20),
                    },
                    other => DxfGeom::Other {
                        raw_type: other.to_string(),
                    },
                };

                entities.push(DxfEntity {
                    handle,
                    synthetic_handle,
                    entity_type: etype,
                    layer,
                    start_line,
                    end_line,
                    geom,
                });
            }
            _ => {
                p += 1;
            }
        }
    }

    let (units_name, units_to_mm) = units_meta(insunits);
    DxfDocument {
        acad_ver,
        insunits,
        units_name: units_name.to_string(),
        units_to_mm,
        layers,
        entities,
        entities_endsec_line,
        layer_endtab_line,
    }
}

// ============================================================================
// 2. Editable Layer/Block Mapping Profile (`dxf_map.json`) & Inventory
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfMappingProfile {
    pub version: String,
    pub layer_rules: BTreeMap<String, Vec<String>>,
}

impl Default for DxfMappingProfile {
    fn default() -> Self {
        let mut r = BTreeMap::new();
        r.insert("civil.boundary_edge".into(), vec!["BOUNDARY".into(), "PERIMETER".into(), "SETBACK".into()]);
        r.insert("civil.track_rail".into(), vec!["RAIL".into(), "TRACK".into()]);
        r.insert("civil.cable_trench".into(), vec!["TRENCH".into(), "DUCT".into(), "UG_PWR".into(), "E-UG".into(), "MV_CABLE".into()]);
        r.insert("civil.drain_pipe".into(), vec!["DRAIN".into(), "STORM".into(), "SEWER".into(), "SW_PIPE".into()]);
        r.insert("civil.manhole".into(), vec!["MANHOLE".into(), "C-MH".into(), "DRAW_PIT".into(), "PIT".into()]);
        r.insert("civil.clearance_zone".into(), vec!["CLEARANCE".into(), "C-CLEAR".into(), "SWGR_CLEAR".into()]);
        r.insert("sld.equipment".into(), vec!["SLD".into(), "E-SLD".into(), "POWER_SLD".into(), "SWITCHGEAR".into()]);
        r.insert("arch.room".into(), vec!["ROOMS".into(), "A-AREA".into(), "A-ROOM".into()]);
        r.insert("arch.wall".into(), vec!["WALL".into(), "A-WALL".into()]);
        r.insert("arch.door".into(), vec!["DOOR".into(), "A-DOOR".into()]);
        r.insert("arch.fixture".into(), vec!["FIXTURE".into(), "A-FURN".into(), "EQUIP".into()]);
        DxfMappingProfile {
            version: "1.0".into(),
            layer_rules: r,
        }
    }
}

impl DxfMappingProfile {
    pub fn classify_layer(&self, layer: &str) -> String {
        let up = layer.to_ascii_uppercase();
        for (role, pats) in &self.layer_rules {
            if pats.iter().any(|p| up.contains(&p.to_ascii_uppercase())) {
                return role.clone();
            }
        }
        if up.contains("TEXT") || up.contains("ANNO") || up.contains("DIM") || up.contains("TITLE") {
            return "annotation".into();
        }
        "unclassified".into()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerSummary {
    pub layer: String,
    pub inferred_role: String,
    pub count: usize,
    pub entity_types: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockInsertSummary {
    pub handle: String,
    pub block: String,
    pub layer: String,
    pub pos_mm: [f64; 2],
    pub attribs: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolygonSummary {
    pub handle: String,
    pub layer: String,
    pub area_m2: f64,
    pub width_m: f64,
    pub depth_m: f64,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfInventory {
    pub source_file: String,
    pub acad_ver: String,
    pub units: String,
    pub units_to_mm: f64,
    pub total_entities: usize,
    pub detected_domain: String,
    pub bbox_m: Option<[f64; 4]>,
    pub layers: Vec<LayerSummary>,
    pub block_inserts: Vec<BlockInsertSummary>,
    pub closed_polygons: Vec<PolygonSummary>,
    pub sample_texts: Vec<String>,
}

fn polygon_area_and_bounds(pts: &[[f64; 2]]) -> (f64, [f64; 4]) {
    let mut area2 = 0.0;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area2 += a[0] * b[1] - b[0] * a[1];
        min_x = min_x.min(a[0]);
        min_y = min_y.min(a[1]);
        max_x = max_x.max(a[0]);
        max_y = max_y.max(a[1]);
    }
    (0.5 * area2.abs(), [min_x, min_y, max_x, max_y])
}

fn detect_domain(doc: &DxfDocument, map: &DxfMappingProfile) -> String {
    let (mut civil_hits, mut sld_hits, mut arch_hits) = (0_usize, 0_usize, 0_usize);
    for e in &doc.entities {
        let role = map.classify_layer(&e.layer);
        if role.starts_with("civil.") {
            civil_hits += 1;
        } else if role.starts_with("sld.") {
            sld_hits += 1;
        } else if role.starts_with("arch.") {
            arch_hits += 1;
        }
        if let DxfGeom::Insert { block, attribs, .. } = &e.geom {
            let bu = block.to_ascii_uppercase();
            if bu.contains("XFMR") || bu.contains("TX_") || bu.contains("SLD_") || bu.contains("VCB") || bu.contains("MCCB") || bu.contains("VFD") {
                sld_hits += 3;
            }
            if attribs.iter().any(|a| matches!(a.tag.to_ascii_uppercase().as_str(), "KVA" | "UK_PCT" | "ICU_KA" | "FROM_BUS" | "TO_BUS")) {
                sld_hits += 3;
            }
            if bu.contains("MANHOLE") || bu.contains("MH_") || bu.contains("TRACK") {
                civil_hits += 2;
            }
        }
    }
    if sld_hits > 0 && sld_hits >= civil_hits && sld_hits >= arch_hits {
        "elec.sld".into()
    } else if civil_hits > 0 && civil_hits >= arch_hits {
        "civil".into()
    } else if arch_hits > 0 {
        "arch".into()
    } else {
        "civil".into()
    }
}

pub fn inspect_dxf_doc(source_file: &str, doc: &DxfDocument, map: &DxfMappingProfile) -> DxfInventory {
    let s = doc.units_to_mm;
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    let mut by_layer: BTreeMap<String, (usize, BTreeMap<String, usize>)> = BTreeMap::new();
    let mut block_inserts: Vec<BlockInsertSummary> = Vec::new();
    let mut texts: Vec<(f64, f64, String)> = Vec::new();

    for e in &doc.entities {
        if let Some(b) = e.bbox() {
            min_x = min_x.min(b[0] * s);
            min_y = min_y.min(b[1] * s);
            max_x = max_x.max(b[2] * s);
            max_y = max_y.max(b[3] * s);
        }
        let entry = by_layer.entry(e.layer.clone()).or_insert_with(|| (0, BTreeMap::new()));
        entry.0 += 1;
        *entry.1.entry(e.entity_type.clone()).or_insert(0) += 1;

        match &e.geom {
            DxfGeom::Insert { block, x, y, attribs, .. } => {
                let amap: BTreeMap<String, String> = attribs
                    .iter()
                    .map(|a| (a.tag.clone(), a.value.clone()))
                    .collect();
                block_inserts.push(BlockInsertSummary {
                    handle: e.handle.clone(),
                    block: block.clone(),
                    layer: e.layer.clone(),
                    pos_mm: [x * s, y * s],
                    attribs: amap,
                });
            }
            DxfGeom::Text { x, y, text, .. } if !text.is_empty() => {
                texts.push((x * s, y * s, text.clone()));
            }
            _ => {}
        }
    }

    let mut closed_polygons: Vec<PolygonSummary> = Vec::new();
    for e in &doc.entities {
        if let DxfGeom::Polyline { points, closed } = &e.geom {
            if *closed && points.len() >= 3 {
                let scaled: Vec<[f64; 2]> = points.iter().map(|p| [p[0] * s, p[1] * s]).collect();
                let (area_mm2, b) = polygon_area_and_bounds(&scaled);
                let label = texts
                    .iter()
                    .find(|(tx, ty, _)| *tx >= b[0] && *tx <= b[2] && *ty >= b[1] && *ty <= b[3])
                    .map(|(_, _, t)| t.clone());
                closed_polygons.push(PolygonSummary {
                    handle: e.handle.clone(),
                    layer: e.layer.clone(),
                    area_m2: (area_mm2 / 1_000_000.0 * 100.0).round() / 100.0,
                    width_m: ((b[2] - b[0]) / 1000.0 * 100.0).round() / 100.0,
                    depth_m: ((b[3] - b[1]) / 1000.0 * 100.0).round() / 100.0,
                    label,
                });
            }
        }
    }

    let layers: Vec<LayerSummary> = by_layer
        .into_iter()
        .map(|(layer, (count, entity_types))| LayerSummary {
            inferred_role: map.classify_layer(&layer),
            layer,
            count,
            entity_types,
        })
        .collect();

    let bbox_m = if min_x.is_finite() {
        Some([
            (min_x / 1000.0 * 100.0).round() / 100.0,
            (min_y / 1000.0 * 100.0).round() / 100.0,
            (max_x / 1000.0 * 100.0).round() / 100.0,
            (max_y / 1000.0 * 100.0).round() / 100.0,
        ])
    } else {
        None
    };

    DxfInventory {
        source_file: source_file.to_string(),
        acad_ver: doc.acad_ver.clone(),
        units: doc.units_name.clone(),
        units_to_mm: doc.units_to_mm,
        total_entities: doc.entities.len(),
        detected_domain: detect_domain(doc, map),
        bbox_m,
        layers,
        block_inserts,
        closed_polygons,
        sample_texts: texts.into_iter().map(|(_, _, t)| t).take(30).collect(),
    }
}

pub fn format_inventory_text(inv: &DxfInventory) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "=== DXF DRAWING INVENTORY: {} ===", inv.source_file);
    let _ = writeln!(
        out,
        "AutoCAD: {} | Units: {} (scale->mm: {}) | Entities: {} | Detected Domain: {}",
        inv.acad_ver, inv.units, inv.units_to_mm, inv.total_entities, inv.detected_domain
    );
    if let Some(b) = inv.bbox_m {
        let _ = writeln!(
            out,
            "Extents (m): ({:.2}, {:.2}) .. ({:.2}, {:.2})  [{:.2}m x {:.2}m]",
            b[0],
            b[1],
            b[2],
            b[3],
            b[2] - b[0],
            b[3] - b[1]
        );
    }
    let _ = writeln!(out, "\nLayers ({}):", inv.layers.len());
    for l in &inv.layers {
        let types: Vec<String> = l.entity_types.iter().map(|(k, v)| format!("{k}:{v}")).collect();
        let _ = writeln!(
            out,
            "  - {:<22} role={:<20} count={:<4} [{}]",
            l.layer,
            l.inferred_role,
            l.count,
            types.join(", ")
        );
    }
    if !inv.block_inserts.is_empty() {
        let _ = writeln!(out, "\nBlock Inserts with Attributes ({}):", inv.block_inserts.len());
        for b in &inv.block_inserts {
            let attrs: Vec<String> = b.attribs.iter().map(|(k, v)| format!("{k}={v}")).collect();
            let _ = writeln!(
                out,
                "  - [handle={}] {} on {} at ({:.2}m, {:.2}m) {{ {} }}",
                b.handle,
                b.block,
                b.layer,
                b.pos_mm[0] / 1000.0,
                b.pos_mm[1] / 1000.0,
                attrs.join(", ")
            );
        }
    }
    if !inv.closed_polygons.is_empty() {
        let _ = writeln!(out, "\nClosed Polygons / Rooms ({}):", inv.closed_polygons.len());
        for p in &inv.closed_polygons {
            let _ = writeln!(
                out,
                "  - [handle={}] layer={} label={:?} size={:.2}m x {:.2}m ({:.2} m2)",
                p.handle, p.layer, p.label, p.width_m, p.depth_m, p.area_m2
            );
        }
    }
    out
}

// ============================================================================
// 3. Lossless Lockfile & Semantic Lifter (`edl import-dxf`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockedEntity {
    pub edl_id: String,
    pub edl_kind: String,
    pub dxf_handle: String,
    pub dxf_layer: String,
    pub dxf_type: String,
    pub start_line: usize,
    pub end_line: usize,
    /// Original coordinates in DXF native units (`mm` / `units_to_mm`).
    pub orig_points_mm: Vec<[f64; 2]>,
    /// Original `ATTRIB` / `TEXT` values keyed by canonical property name -> `(orig_val, value_line, attrib_tag)`.
    pub orig_attribs: BTreeMap<String, (String, usize, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfLockfile {
    pub schema_version: String,
    pub base_dxf_path: String,
    pub domain: String,
    pub units_to_mm: f64,
    pub entities: Vec<LockedEntity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfLiftReport {
    pub domain: String,
    pub edl_path: PathBuf,
    pub lock_path: PathBuf,
    pub map_path: PathBuf,
    pub lifted_entities: usize,
    pub source_entities: usize,
}

fn sanitize_ident(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else if ch == '-' || ch == ' ' || ch == '.' {
            out.push('_');
        }
    }
    while out.contains("__") {
        out = out.replace("__", "_");
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        return fallback.to_string();
    }
    if out.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        format!("E_{out}")
    } else {
        out
    }
}

fn find_attr<'a>(attribs: &'a [DxfAttrib], keys: &[&str]) -> Option<&'a DxfAttrib> {
    for k in keys {
        if let Some(a) = attribs.iter().find(|a| a.tag.eq_ignore_ascii_case(k)) {
            return Some(a);
        }
    }
    None
}

fn parse_first_f64(s: &str) -> Option<f64> {
    let mut buf = String::new();
    let mut started = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() || ch == '.' || (ch == '-' && !started) {
            buf.push(ch);
            started = true;
        } else if started {
            break;
        }
    }
    buf.parse::<f64>().ok()
}

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

fn nearest_text<'a>(pos: [f64; 2], texts: &'a [(f64, f64, String, usize)], max_dist: f64) -> Option<&'a (f64, f64, String, usize)> {
    texts
        .iter()
        .filter_map(|t| {
            let d = dist2(pos, [t.0, t.1]);
            (d <= max_dist).then_some((d, t))
        })
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(_, t)| t)
}

/// Lift an AutoCAD `.dxf` (or `.dwg`) into a verifiable `.edl` + lossless `.dxf.lock.json` + editable `.dxf_map.json`.
pub fn lift_dxf_project(
    input_path: &Path,
    out_dir: &Path,
    domain_override: Option<&str>,
    map_override: Option<&Path>,
) -> Result<DxfLiftReport, String> {
    let dxf_path = resolve_dxf_input(input_path)?;
    let raw = fs::read_to_string(&dxf_path)
        .map_err(|e| format!("Failed to read DXF '{}': {e}", dxf_path.display()))?;
    let doc = parse_dxf_document(&raw);

    let map: DxfMappingProfile = if let Some(mp) = map_override {
        let mt = fs::read_to_string(mp)
            .map_err(|e| format!("Failed to read mapping profile '{}': {e}", mp.display()))?;
        serde_json::from_str(&mt).map_err(|e| format!("Invalid mapping JSON: {e}"))?
    } else {
        DxfMappingProfile::default()
    };

    let domain = match domain_override {
        Some("auto") | None => detect_domain(&doc, &map),
        Some("sld") => "elec.sld".to_string(),
        Some(other) => other.to_string(),
    };

    fs::create_dir_all(out_dir)
        .map_err(|e| format!("Failed to create output directory '{}': {e}", out_dir.display()))?;
    let stem = input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("imported_drawing");
    let proj_name = sanitize_ident(stem, "ImportedDxf");

    let (edl_source, locked_entities) = match domain.as_str() {
        "elec.sld" => lift_sld_dxf(&proj_name, &doc),
        "arch" => lift_arch_dxf(&proj_name, &doc, &map),
        _ => lift_civil_dxf(&proj_name, &doc, &map),
    };

    let edl_path = out_dir.join(format!("{stem}.edl"));
    let lock_path = out_dir.join(format!("{stem}.dxf.lock.json"));
    let map_path = out_dir.join(format!("{stem}.dxf_map.json"));

    let lock = DxfLockfile {
        schema_version: "1.0".into(),
        base_dxf_path: dxf_path
            .canonicalize()
            .unwrap_or(dxf_path)
            .to_string_lossy()
            .to_string(),
        domain: domain.clone(),
        units_to_mm: doc.units_to_mm,
        entities: locked_entities,
    };

    fs::write(&edl_path, &edl_source)
        .map_err(|e| format!("Failed to write '{}': {e}", edl_path.display()))?;
    fs::write(
        &lock_path,
        serde_json::to_string_pretty(&lock).unwrap_or_default(),
    )
    .map_err(|e| format!("Failed to write '{}': {e}", lock_path.display()))?;
    fs::write(
        &map_path,
        serde_json::to_string_pretty(&map).unwrap_or_default(),
    )
    .map_err(|e| format!("Failed to write '{}': {e}", map_path.display()))?;

    Ok(DxfLiftReport {
        domain,
        edl_path,
        lock_path,
        map_path,
        lifted_entities: lock.entities.len(),
        source_entities: doc.entities.len(),
    })
}

fn lift_civil_dxf(
    proj_name: &str,
    doc: &DxfDocument,
    map: &DxfMappingProfile,
) -> (String, Vec<LockedEntity>) {
    let s = doc.units_to_mm;
    let mut locked: Vec<LockedEntity> = Vec::new();
    let mut edl = String::new();
    let _ = writeln!(
        edl,
        "// Auto-lifted from AutoCAD DXF ({}, units: {}) by EDL v3.7.0",
        doc.acad_ver, doc.units_name
    );
    let _ = writeln!(edl, "project \"{proj_name}\" {{");
    let _ = writeln!(edl, "  units: mm");
    let _ = writeln!(edl, "  civil_works SiteCivil {{");

    let texts: Vec<(f64, f64, String, usize)> = doc
        .entities
        .iter()
        .filter_map(|e| match &e.geom {
            DxfGeom::Text { x, y, text, value_line, .. } if !text.is_empty() => {
                Some((*x * s, *y * s, text.clone(), *value_line))
            }
            _ => None,
        })
        .collect();

    // Collect manholes first so drain pipes can snap to their IDs
    let mut manholes: Vec<(String, [f64; 2])> = Vec::new();
    let mut rails: Vec<(String, [f64; 2], [f64; 2], &DxfEntity)> = Vec::new();
    let mut used_ids: BTreeSet<String> = BTreeSet::new();
    let mut unique_id = |base: String| -> String {
        if used_ids.insert(base.clone()) {
            return base;
        }
        let mut n = 2;
        loop {
            let cand = format!("{base}_{n}");
            if used_ids.insert(cand.clone()) {
                return cand;
            }
            n += 1;
        }
    };

    // 1. Site boundary edges
    let mut b_idx = 1;
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "civil.boundary_edge" {
            continue;
        }
        if let DxfGeom::Line { x0, y0, x1, y1 } = e.geom {
            let id = unique_id(format!("BoundaryEdge_{b_idx}"));
            b_idx += 1;
            let (p0, p1) = ([x0 * s, y0 * s], [x1 * s, y1 * s]);
            let _ = writeln!(edl, "    boundary_edge {id} {{");
            let _ = writeln!(edl, "      from: ({:.1}mm, {:.1}mm)", p0[0], p0[1]);
            let _ = writeln!(edl, "      to: ({:.1}mm, {:.1}mm)", p1[0], p1[1]);
            let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
            let _ = writeln!(edl, "    }}");
            locked.push(LockedEntity {
                edl_id: id,
                edl_kind: "civil.boundary_edge".into(),
                dxf_handle: e.handle.clone(),
                dxf_layer: e.layer.clone(),
                dxf_type: e.entity_type.clone(),
                start_line: e.start_line,
                end_line: e.end_line,
                orig_points_mm: vec![p0, p1],
                orig_attribs: BTreeMap::new(),
            });
        }
    }

    // 2. Industrial tracks / rails (collect first so we can auto-pair parallel runs)
    let mut r_idx = 1;
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "civil.track_rail" {
            continue;
        }
        if let DxfGeom::Line { x0, y0, x1, y1 } = e.geom {
            let mid = [0.5 * (x0 + x1) * s, 0.5 * (y0 + y1) * s];
            let lbl = nearest_text(mid, &texts, 3000.0)
                .map(|t| sanitize_ident(&t.2, &format!("TrackRail_{r_idx}")))
                .unwrap_or_else(|| format!("TrackRail_{r_idx}"));
            let id = unique_id(lbl);
            r_idx += 1;
            rails.push((id, [x0 * s, y0 * s], [x1 * s, y1 * s], e));
        }
    }
    rails.sort_by(|a, b| a.1[1].partial_cmp(&b.1[1]).unwrap_or(std::cmp::Ordering::Equal));
    for (idx, (id, p0, p1, e)) in rails.iter().enumerate() {
        let _ = writeln!(edl, "    track_rail {id} {{");
        let _ = writeln!(edl, "      from: ({:.1}mm, {:.1}mm)", p0[0], p0[1]);
        let _ = writeln!(edl, "      to: ({:.1}mm, {:.1}mm)", p1[0], p1[1]);
        if idx == 0 {
            let _ = writeln!(edl, "      min_setback: 3000mm");
            if rails.len() >= 2 {
                let d_est = (rails[1].1[1] - p0[1]).abs();
                let target_g = if (d_est - 15_000.0).abs() < 2000.0 {
                    15_000.0
                } else {
                    d_est.round()
                };
                let _ = writeln!(edl, "      gauge_pair: {}", rails[1].0);
                let _ = writeln!(edl, "      target_gauge: {:.1}mm", target_g);
                let _ = writeln!(edl, "      max_gauge_tol: 10mm");
            }
        }
        let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
        let _ = writeln!(edl, "    }}");
        locked.push(LockedEntity {
            edl_id: id.clone(),
            edl_kind: "civil.track_rail".into(),
            dxf_handle: e.handle.clone(),
            dxf_layer: e.layer.clone(),
            dxf_type: e.entity_type.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            orig_points_mm: vec![*p0, *p1],
            orig_attribs: BTreeMap::new(),
        });
    }

    // 3. Manholes (INSERT with INVERT_M / GROUND_M attribs, or CIRCLE on C-MH)
    let mut mh_idx = 1;
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "civil.manhole" {
            continue;
        }
        match &e.geom {
            DxfGeom::Insert { x, y, attribs, .. } => {
                let tag_a = find_attr(attribs, &["TAG", "ID", "NAME", "MH_ID"]);
                let inv_a = find_attr(attribs, &["INVERT_M", "INVERT", "IL", "IL_M"]);
                let gnd_a = find_attr(attribs, &["GROUND_M", "GROUND", "GL", "GL_M", "COVER_EL"]);
                let dia_a = find_attr(attribs, &["DIA_MM", "DIAMETER"]);
                let kind_a = find_attr(attribs, &["KIND", "TYPE"]);
                let raw_name = tag_a.map(|a| a.value.as_str()).unwrap_or("");
                let id = unique_id(sanitize_ident(raw_name, &format!("MH_{mh_idx:02}")));
                mh_idx += 1;
                let inv_m = inv_a.and_then(|a| parse_first_f64(&a.value)).unwrap_or(1.50);
                let gnd_m = gnd_a.and_then(|a| parse_first_f64(&a.value)).unwrap_or(3.50);
                let dia_mm = dia_a.and_then(|a| parse_first_f64(&a.value)).unwrap_or(1200.0);
                let kind = kind_a.map(|a| a.value.as_str()).unwrap_or("stormwater");
                let pos = [*x * s, *y * s];
                manholes.push((id.clone(), pos));

                let mut orig_attribs = BTreeMap::new();
                if let Some(a) = inv_a {
                    orig_attribs.insert("invert_level_m".into(), (a.value.clone(), a.value_line, a.tag.clone()));
                }
                if let Some(a) = gnd_a {
                    orig_attribs.insert("ground_level_m".into(), (a.value.clone(), a.value_line, a.tag.clone()));
                }

                let _ = writeln!(edl, "    manhole {id} {{");
                let _ = writeln!(edl, "      at: ({:.1}mm, {:.1}mm)", pos[0], pos[1]);
                let _ = writeln!(edl, "      invert_level: {:.3}m", inv_m);
                let _ = writeln!(edl, "      ground_level: {:.3}m", gnd_m);
                let _ = writeln!(edl, "      diameter: {:.0}mm", dia_mm);
                let _ = writeln!(edl, "      kind: \"{kind}\"");
                let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
                let _ = writeln!(edl, "    }}");
                locked.push(LockedEntity {
                    edl_id: id,
                    edl_kind: "civil.manhole".into(),
                    dxf_handle: e.handle.clone(),
                    dxf_layer: e.layer.clone(),
                    dxf_type: e.entity_type.clone(),
                    start_line: e.start_line,
                    end_line: e.end_line,
                    orig_points_mm: vec![pos],
                    orig_attribs,
                });
            }
            DxfGeom::Circle { cx, cy, r } => {
                let pos = [*cx * s, *cy * s];
                let lbl = nearest_text(pos, &texts, 2500.0);
                let id = unique_id(
                    lbl.map(|t| sanitize_ident(&t.2, &format!("MH_{mh_idx:02}")))
                        .unwrap_or_else(|| format!("MH_{mh_idx:02}")),
                );
                mh_idx += 1;
                manholes.push((id.clone(), pos));
                let _ = writeln!(edl, "    manhole {id} {{");
                let _ = writeln!(edl, "      at: ({:.1}mm, {:.1}mm)", pos[0], pos[1]);
                let _ = writeln!(edl, "      invert_level: 1.500m");
                let _ = writeln!(edl, "      ground_level: 3.500m");
                let _ = writeln!(edl, "      diameter: {:.0}mm", (*r * 2.0 * s).max(1000.0));
                let _ = writeln!(edl, "      kind: \"stormwater\"");
                let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
                let _ = writeln!(edl, "    }}");
                locked.push(LockedEntity {
                    edl_id: id,
                    edl_kind: "civil.manhole".into(),
                    dxf_handle: e.handle.clone(),
                    dxf_layer: e.layer.clone(),
                    dxf_type: e.entity_type.clone(),
                    start_line: e.start_line,
                    end_line: e.end_line,
                    orig_points_mm: vec![pos],
                    orig_attribs: BTreeMap::new(),
                });
            }
            _ => {}
        }
    }

    // 4. Drainage pipes (LINE/POLYLINE on C-DRAIN/C-STORM snapped to nearest manholes)
    let mut dp_idx = 1;
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "civil.drain_pipe" {
            continue;
        }
        let ends = match &e.geom {
            DxfGeom::Line { x0, y0, x1, y1 } => Some(([*x0 * s, *y0 * s], [*x1 * s, *y1 * s])),
            DxfGeom::Polyline { points, .. } if points.len() >= 2 => Some((
                [points[0][0] * s, points[0][1] * s],
                [points[points.len() - 1][0] * s, points[points.len() - 1][1] * s],
            )),
            _ => None,
        };
        if let Some((p0, p1)) = ends {
            let snap_mh = |pt: [f64; 2]| -> Option<String> {
                manholes
                    .iter()
                    .map(|(mid, mpos)| (dist2(pt, *mpos), mid))
                    .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
                    .filter(|(d, _)| *d <= 3000.0)
                    .map(|(_, mid)| mid.clone())
            };
            if let (Some(from_pit), Some(to_pit)) = (snap_mh(p0), snap_mh(p1)) {
                let id = unique_id(format!("StormPipe_{dp_idx:02}"));
                dp_idx += 1;
                let _ = writeln!(edl, "    drain_pipe {id} {{");
                let _ = writeln!(edl, "      from_pit: {from_pit}");
                let _ = writeln!(edl, "      to_pit: {to_pit}");
                let _ = writeln!(edl, "      diameter: 450mm");
                let _ = writeln!(edl, "      min_slope_pct: 0.5");
                let _ = writeln!(edl, "      min_cover: 600mm");
                let _ = writeln!(edl, "      material: \"HDPE\"");
                let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
                let _ = writeln!(edl, "    }}");
                locked.push(LockedEntity {
                    edl_id: id,
                    edl_kind: "civil.drain_pipe".into(),
                    dxf_handle: e.handle.clone(),
                    dxf_layer: e.layer.clone(),
                    dxf_type: e.entity_type.clone(),
                    start_line: e.start_line,
                    end_line: e.end_line,
                    orig_points_mm: vec![p0, p1],
                    orig_attribs: BTreeMap::new(),
                });
            }
        }
    }

    // 5. Underground MV/LV cable trenches
    let mut tr_idx = 1;
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "civil.cable_trench" {
            continue;
        }
        let pts: Vec<[f64; 2]> = match &e.geom {
            DxfGeom::Polyline { points, .. } if points.len() >= 2 => {
                points.iter().map(|p| [p[0] * s, p[1] * s]).collect()
            }
            DxfGeom::Line { x0, y0, x1, y1 } => vec![[*x0 * s, *y0 * s], [*x1 * s, *y1 * s]],
            _ => Vec::new(),
        };
        if pts.len() >= 2 {
            let id = unique_id(format!("MV_Trench_{tr_idx:02}"));
            tr_idx += 1;
            let kv = if e.layer.to_ascii_uppercase().contains("33") {
                33.0
            } else if e.layer.to_ascii_uppercase().contains("LV") || e.layer.to_ascii_uppercase().contains("400") {
                0.4
            } else {
                11.0
            };
            let pts_str: String = pts
                .iter()
                .map(|p| format!("({:.1}mm, {:.1}mm)", p[0], p[1]))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(edl, "    cable_trench {id} {{");
            let _ = writeln!(edl, "      points: [{pts_str}]");
            let _ = writeln!(edl, "      voltage_kv: {kv:.1}");
            let _ = writeln!(edl, "      cable_od: 78mm");
            let _ = writeln!(edl, "      min_bend_mult: 15");
            let _ = writeln!(edl, "      ducts: 4");
            let _ = writeln!(edl, "      duct_diameter: 160mm");
            let _ = writeln!(edl, "      cables_per_duct: 1");
            let _ = writeln!(edl, "      burial_depth: 1000mm");
            let _ = writeln!(edl, "      min_utility_sep: 1000mm");
            let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
            let _ = writeln!(edl, "    }}");
            locked.push(LockedEntity {
                edl_id: id,
                edl_kind: "civil.cable_trench".into(),
                dxf_handle: e.handle.clone(),
                dxf_layer: e.layer.clone(),
                dxf_type: e.entity_type.clone(),
                start_line: e.start_line,
                end_line: e.end_line,
                orig_points_mm: pts,
                orig_attribs: BTreeMap::new(),
            });
        }
    }

    // 6. Clearance zones (closed LWPOLYLINE on C-CLEAR*)
    let mut cz_idx = 1;
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "civil.clearance_zone" {
            continue;
        }
        if let DxfGeom::Polyline { points, closed } = &e.geom {
            if *closed && points.len() >= 3 {
                let scaled: Vec<[f64; 2]> = points.iter().map(|p| [p[0] * s, p[1] * s]).collect();
                let (_, b) = polygon_area_and_bounds(&scaled);
                let id = unique_id(format!("ClearZone_{cz_idx:02}"));
                cz_idx += 1;
                let _ = writeln!(edl, "    clearance_zone {id} {{");
                let _ = writeln!(
                    edl,
                    "      rect: ({:.1}mm, {:.1}mm, {:.1}mm, {:.1}mm)",
                    b[0], b[1], b[2], b[3]
                );
                let _ = writeln!(edl, "      kind: \"switchgear_front\"");
                let _ = writeln!(edl, "      min_clear: 1500mm");
                let _ = writeln!(edl, "      dxf_handle: \"{}\"", e.handle);
                let _ = writeln!(edl, "    }}");
                locked.push(LockedEntity {
                    edl_id: id,
                    edl_kind: "civil.clearance_zone".into(),
                    dxf_handle: e.handle.clone(),
                    dxf_layer: e.layer.clone(),
                    dxf_type: e.entity_type.clone(),
                    start_line: e.start_line,
                    end_line: e.end_line,
                    orig_points_mm: vec![[b[0], b[1]], [b[2], b[3]]],
                    orig_attribs: BTreeMap::new(),
                });
            }
        }
    }

    let _ = writeln!(edl, "  }}");
    let _ = writeln!(edl, "}}");
    (edl, locked)
}

fn parse_cable_spec(spec: &str) -> (usize, f64) {
    let low = spec.to_ascii_lowercase();
    let parallel_runs = if let Some(idx) = low.find("x(") {
        low[..idx].trim().parse::<usize>().unwrap_or(1).max(1)
    } else {
        1
    };
    let area = if let Some(mm_idx) = low.find("mm") {
        let before = &low[..mm_idx];
        let num_str: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        num_str.parse::<f64>().unwrap_or(120.0)
    } else {
        120.0
    };
    (parallel_runs, area)
}

fn lift_sld_dxf(proj_name: &str, doc: &DxfDocument) -> (String, Vec<LockedEntity>) {
    let s = doc.units_to_mm;
    let mut locked: Vec<LockedEntity> = Vec::new();
    let mut edl = String::new();
    let _ = writeln!(
        edl,
        "// Auto-lifted Power Single-Line Diagram from AutoCAD DXF ({}) by EDL v3.7.0",
        doc.acad_ver
    );
    let _ = writeln!(edl, "project \"{proj_name}\" {{");
    let _ = writeln!(edl, "  units: mm");
    let _ = writeln!(edl, "  power_sld MainPowerSld {{");
    let _ = writeln!(edl, "    title: \"{proj_name} — SUBSTATION & BUILDING POWER SLD\"");
    let _ = writeln!(edl, "    standard: \"IEC 60909 / IEC 60364\"");

    let mut buses_emitted: BTreeSet<String> = BTreeSet::new();
    let mut bus_voltage_default = 400.0_f64;

    for e in &doc.entities {
        if let DxfGeom::Insert { attribs, .. } = &e.geom {
            if let Some(a) = find_attr(attribs, &["LV_V", "VOLTAGE_V"]) {
                if let Some(v) = parse_first_f64(&a.value) {
                    if v >= 200.0 {
                        bus_voltage_default = v;
                    }
                }
            }
        }
    }

    // Emit buses first
    for e in &doc.entities {
        let DxfGeom::Insert { block, x, y, attribs, .. } = &e.geom else {
            continue;
        };
        let bu = block.to_ascii_uppercase();
        if !(bu.contains("BUS") || bu.contains("SWBD") || bu.contains("PANEL")) {
            continue;
        }
        let id = sanitize_ident(
            find_attr(attribs, &["TAG", "ID", "BUS"]).map(|a| a.value.as_str()).unwrap_or("MSB1"),
            "MSB1",
        );
        if !buses_emitted.insert(id.clone()) {
            continue;
        }
        let v = find_attr(attribs, &["VOLTAGE_V", "LV_V"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(bus_voltage_default);
        let rating_a = find_attr(attribs, &["RATING_A", "AMPS"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(3200.0);
        let icu_ka = find_attr(attribs, &["ICU_KA", "KA"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(65.0);
        let tier = find_attr(attribs, &["TIER"]).map(|a| a.value.as_str()).unwrap_or("main");
        let label = find_attr(attribs, &["LABEL", "DESC"]).map(|a| a.value.as_str()).unwrap_or(&id);

        let mut orig_attribs = BTreeMap::new();
        for (k, keys) in [("rating_a", &["RATING_A", "AMPS"][..]), ("icu_ka", &["ICU_KA", "KA"][..])] {
            if let Some(a) = find_attr(attribs, keys) {
                orig_attribs.insert(k.into(), (a.value.clone(), a.value_line, a.tag.clone()));
            }
        }

        let _ = writeln!(edl, "    bus {id} {{");
        let _ = writeln!(edl, "      label: \"{label}\"");
        let _ = writeln!(edl, "      voltage_v: {v:.0}");
        let _ = writeln!(edl, "      system: \"TN-S\"");
        let _ = writeln!(edl, "      rating_a: {rating_a:.0}");
        let _ = writeln!(edl, "      icu_ka: {icu_ka:.0}");
        let _ = writeln!(edl, "      tier: {tier}");
        let _ = writeln!(edl, "    }}");
        locked.push(LockedEntity {
            edl_id: id,
            edl_kind: "sld.bus".into(),
            dxf_handle: e.handle.clone(),
            dxf_layer: e.layer.clone(),
            dxf_type: e.entity_type.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            orig_points_mm: vec![[*x * s, *y * s]],
            orig_attribs,
        });
    }

    // Emit transformers / generators as `source <ID>: transformer|generator`
    for e in &doc.entities {
        let DxfGeom::Insert { block, x, y, attribs, .. } = &e.geom else {
            continue;
        };
        let bu = block.to_ascii_uppercase();
        let is_tx = bu.contains("TX") || bu.contains("XFMR") || bu.contains("TR_");
        let is_gen = bu.contains("GEN");
        if !is_tx && !is_gen {
            continue;
        }
        let id = sanitize_ident(
            find_attr(attribs, &["TAG", "ID"]).map(|a| a.value.as_str()).unwrap_or("TX1"),
            "TX1",
        );
        let kva = find_attr(attribs, &["KVA", "RATING_KVA"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(2000.0);
        let uk = find_attr(attribs, &["UK_PCT", "Z_PCT"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(6.0);
        let hv = find_attr(attribs, &["HV_KV"]).and_then(|a| parse_first_f64(&a.value)).unwrap_or(11.0);
        let lv = find_attr(attribs, &["LV_V"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(bus_voltage_default);
        let bus = find_attr(attribs, &["BUS", "TO_BUS"])
            .map(|a| sanitize_ident(&a.value, "MSB1"))
            .unwrap_or_else(|| "MSB1".into());
        let incomer_a = find_attr(attribs, &["INCOMER_A", "RATING_A"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(3200.0);
        let icu_ka = find_attr(attribs, &["ICU_KA"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(65.0);

        let mut orig_attribs = BTreeMap::new();
        for (k, keys) in [
            ("rating_kva", &["KVA", "RATING_KVA"][..]),
            ("incomer_a", &["INCOMER_A", "RATING_A"][..]),
            ("icu_ka", &["ICU_KA"][..]),
        ] {
            if let Some(a) = find_attr(attribs, keys) {
                orig_attribs.insert(k.into(), (a.value.clone(), a.value_line, a.tag.clone()));
            }
        }

        let skind = if is_tx { "transformer" } else { "generator" };
        let _ = writeln!(edl, "    source {id}: {skind} {{");
        let _ = writeln!(edl, "      label: \"{id}\"");
        let _ = writeln!(edl, "      rating_kva: {kva:.0}");
        if is_tx {
            let _ = writeln!(edl, "      hv_kv: {hv:.1}");
            let _ = writeln!(edl, "      lv_v: {lv:.0}");
            let _ = writeln!(edl, "      uk_pct: {uk:.1}");
            let _ = writeln!(edl, "      vector: \"Dyn11\"");
        }
        let _ = writeln!(edl, "      bus: {bus}");
        let _ = writeln!(edl, "      incomer: \"QF_{id}\"");
        let _ = writeln!(edl, "      incomer_a: {incomer_a:.0}");
        let _ = writeln!(edl, "      icu_ka: {icu_ka:.0}");
        let _ = writeln!(edl, "    }}");
        locked.push(LockedEntity {
            edl_id: id,
            edl_kind: "sld.source".into(),
            dxf_handle: e.handle.clone(),
            dxf_layer: e.layer.clone(),
            dxf_type: e.entity_type.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            orig_points_mm: vec![[*x * s, *y * s]],
            orig_attribs,
        });
    }

    // Emit feeders
    for e in &doc.entities {
        let DxfGeom::Insert { block, x, y, attribs, .. } = &e.geom else {
            continue;
        };
        let bu = block.to_ascii_uppercase();
        if !(bu.contains("FEEDER") || bu.contains("CABLE") || bu.contains("CB_")) {
            continue;
        }
        let id = sanitize_ident(
            find_attr(attribs, &["TAG", "ID"]).map(|a| a.value.as_str()).unwrap_or("F1"),
            "F1",
        );
        let from_bus = find_attr(attribs, &["FROM_BUS", "BUS"])
            .map(|a| sanitize_ident(&a.value, "MSB1"))
            .unwrap_or_else(|| "MSB1".into());
        let to_bus = find_attr(attribs, &["TO_BUS"])
            .map(|a| sanitize_ident(&a.value, "SUB_BUS"))
            .unwrap_or_else(|| "SUB_BUS".into());
        let rating_a = find_attr(attribs, &["RATING_A", "BREAKER_A"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(1600.0);
        let icu_ka = find_attr(attribs, &["ICU_KA"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(65.0);
        let cable = find_attr(attribs, &["CABLE"]).map(|a| a.value.as_str()).unwrap_or("2x(3x240mm2) Cu");
        let (parsed_runs, parsed_area) = parse_cable_spec(cable);
        let area_mm2 = find_attr(attribs, &["AREA_MM2"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(parsed_area);
        let parallel_runs = find_attr(attribs, &["PARALLEL_RUNS"])
            .and_then(|a| parse_first_f64(&a.value))
            .map(|v| v.max(1.0) as usize)
            .unwrap_or(parsed_runs);
        let length_m = find_attr(attribs, &["LENGTH_M", "LEN_M"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(120.0);

        let mut orig_attribs = BTreeMap::new();
        for (k, keys) in [
            ("cable", &["CABLE"][..]),
            ("rating_a", &["RATING_A", "BREAKER_A"][..]),
            ("length_m", &["LENGTH_M", "LEN_M"][..]),
            ("icu_ka", &["ICU_KA"][..]),
        ] {
            if let Some(a) = find_attr(attribs, keys) {
                orig_attribs.insert(k.into(), (a.value.clone(), a.value_line, a.tag.clone()));
            }
        }

        let _ = writeln!(edl, "    feeder {id} {{");
        let _ = writeln!(edl, "      from: {from_bus}");
        let _ = writeln!(edl, "      to: {to_bus}");
        let _ = writeln!(edl, "      breaker: \"QF_{id}\"");
        let _ = writeln!(edl, "      kind: acb");
        let _ = writeln!(edl, "      rating_a: {rating_a:.0}");
        let _ = writeln!(edl, "      icu_ka: {icu_ka:.0}");
        let _ = writeln!(edl, "      cable: \"{cable}\"");
        let _ = writeln!(edl, "      area_mm2: {area_mm2:.0}");
        let _ = writeln!(edl, "      parallel_runs: {parallel_runs}");
        let _ = writeln!(edl, "      length_m: {length_m:.1}");
        let _ = writeln!(edl, "    }}");
        locked.push(LockedEntity {
            edl_id: id,
            edl_kind: "sld.feeder".into(),
            dxf_handle: e.handle.clone(),
            dxf_layer: e.layer.clone(),
            dxf_type: e.entity_type.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            orig_points_mm: vec![[*x * s, *y * s]],
            orig_attribs,
        });
    }

    // Emit loads (motors, VFDs, auxiliaries)
    for e in &doc.entities {
        let DxfGeom::Insert { block, x, y, attribs, .. } = &e.geom else {
            continue;
        };
        let bu = block.to_ascii_uppercase();
        if !(bu.contains("MOTOR") || bu.contains("VFD") || bu.contains("LOAD") || bu.contains("AUX")) {
            continue;
        }
        let id = sanitize_ident(
            find_attr(attribs, &["TAG", "ID"]).map(|a| a.value.as_str()).unwrap_or("L1"),
            "L1",
        );
        let bus = find_attr(attribs, &["BUS", "FROM_BUS"])
            .map(|a| sanitize_ident(&a.value, "SUB_BUS"))
            .unwrap_or_else(|| "SUB_BUS".into());
        let kw = find_attr(attribs, &["KW", "POWER_KW"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(150.0);
        let pf = find_attr(attribs, &["PF"]).and_then(|a| parse_first_f64(&a.value)).unwrap_or(0.92);
        let breaker_a = find_attr(attribs, &["RATING_A", "BREAKER_A"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(400.0);
        let icu_ka = find_attr(attribs, &["ICU_KA"]).and_then(|a| parse_first_f64(&a.value)).unwrap_or(50.0);
        let cable = find_attr(attribs, &["CABLE"]).map(|a| a.value.as_str()).unwrap_or("3x120mm2 Cu");
        let (parsed_runs, parsed_area) = parse_cable_spec(cable);
        let area_mm2 = find_attr(attribs, &["AREA_MM2"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(parsed_area);
        let parallel_runs = find_attr(attribs, &["PARALLEL_RUNS"])
            .and_then(|a| parse_first_f64(&a.value))
            .map(|v| v.max(1.0) as usize)
            .unwrap_or(parsed_runs);
        let length_m = find_attr(attribs, &["LENGTH_M", "LEN_M"])
            .and_then(|a| parse_first_f64(&a.value))
            .unwrap_or(35.0);
        let lkind = if bu.contains("MOTOR") || bu.contains("VFD") { "motor" } else { "general" };

        let mut orig_attribs = BTreeMap::new();
        for (k, keys) in [
            ("cable", &["CABLE"][..]),
            ("rating_a", &["RATING_A", "BREAKER_A"][..]),
            ("power_kw", &["KW", "POWER_KW"][..]),
        ] {
            if let Some(a) = find_attr(attribs, keys) {
                orig_attribs.insert(k.into(), (a.value.clone(), a.value_line, a.tag.clone()));
            }
        }

        let _ = writeln!(edl, "    load {id}: {lkind} {{");
        let _ = writeln!(edl, "      label: \"{id}\"");
        let _ = writeln!(edl, "      bus: {bus}");
        let _ = writeln!(edl, "      breaker: \"QF_{id}\"");
        let _ = writeln!(edl, "      rating_a: {breaker_a:.0}");
        let _ = writeln!(edl, "      icu_ka: {icu_ka:.0}");
        let _ = writeln!(edl, "      cable: \"{cable}\"");
        let _ = writeln!(edl, "      area_mm2: {area_mm2:.0}");
        let _ = writeln!(edl, "      parallel_runs: {parallel_runs}");
        let _ = writeln!(edl, "      length_m: {length_m:.1}");
        let _ = writeln!(edl, "      power_kw: {kw:.1}");
        let _ = writeln!(edl, "      pf: {pf:.2}");
        let _ = writeln!(edl, "    }}");
        locked.push(LockedEntity {
            edl_id: id,
            edl_kind: "sld.load".into(),
            dxf_handle: e.handle.clone(),
            dxf_layer: e.layer.clone(),
            dxf_type: e.entity_type.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            orig_points_mm: vec![[*x * s, *y * s]],
            orig_attribs,
        });
    }

    let _ = writeln!(edl, "  }}");
    let _ = writeln!(edl, "}}");
    (edl, locked)
}

fn lift_arch_dxf(
    proj_name: &str,
    doc: &DxfDocument,
    map: &DxfMappingProfile,
) -> (String, Vec<LockedEntity>) {
    let s = doc.units_to_mm;
    let mut locked: Vec<LockedEntity> = Vec::new();
    let mut edl = String::new();
    let texts: Vec<(f64, f64, String, usize)> = doc
        .entities
        .iter()
        .filter_map(|e| match &e.geom {
            DxfGeom::Text { x, y, text, value_line, .. } if !text.is_empty() => {
                Some((*x * s, *y * s, text.clone(), *value_line))
            }
            _ => None,
        })
        .collect();

    let _ = writeln!(edl, "// Auto-lifted Architecture Floor Plan from AutoCAD DXF ({}) by EDL v3.7.0", doc.acad_ver);
    let _ = writeln!(edl, "project \"{proj_name}\" {{");
    let _ = writeln!(edl, "  units: mm");
    let _ = writeln!(edl, "  frame Plan: Frame2");
    let _ = writeln!(edl, "  architecture.defaults {{");
    let _ = writeln!(edl, "    measurement_basis: clear_interior");
    let _ = writeln!(edl, "    exterior_wall: 200mm");
    let _ = writeln!(edl, "    interior_wall: 120mm");
    let _ = writeln!(edl, "  }}");

    let mut rooms: Vec<(String, [f64; 4], &DxfEntity)> = Vec::new();
    let mut r_idx = 1;
    let mut used_ids: BTreeSet<String> = BTreeSet::new();
    for e in &doc.entities {
        if map.classify_layer(&e.layer) != "arch.room" {
            continue;
        }
        if let DxfGeom::Polyline { points, closed } = &e.geom {
            if *closed && points.len() >= 3 {
                let scaled: Vec<[f64; 2]> = points.iter().map(|p| [p[0] * s, p[1] * s]).collect();
                let (_, b) = polygon_area_and_bounds(&scaled);
                let label = texts
                    .iter()
                    .find(|(tx, ty, _, _)| *tx >= b[0] && *tx <= b[2] && *ty >= b[1] && *ty <= b[3])
                    .map(|(_, _, t, _)| sanitize_ident(t, &format!("Room_{r_idx}")))
                    .unwrap_or_else(|| format!("Room_{r_idx}"));
                let mut id = label;
                while !used_ids.insert(id.clone()) {
                    r_idx += 1;
                    id = format!("Room_{r_idx}");
                }
                r_idx += 1;
                rooms.push((id, b, e));
            }
        }
    }

    for (idx, (id, b, e)) in rooms.iter().enumerate() {
        let w = (b[2] - b[0]).max(500.0);
        let h = (b[3] - b[1]).max(500.0);
        let role = if id.to_ascii_lowercase().contains("switch")
            || id.to_ascii_lowercase().contains("tx")
            || id.to_ascii_lowercase().contains("mech")
            || id.to_ascii_lowercase().contains("bath")
        {
            "service"
        } else {
            "habitable"
        };
        let _ = writeln!(edl, "  room {id} {{");
        let _ = writeln!(edl, "    role: {role}");
        let _ = writeln!(edl, "    clear_size: ({w:.0}mm, {h:.0}mm)");
        if idx == 0 {
            let _ = writeln!(edl, "    anchor: southwest at Plan.origin");
        }
        let _ = writeln!(edl, "  }}");
        locked.push(LockedEntity {
            edl_id: id.clone(),
            edl_kind: "arch.room".into(),
            dxf_handle: e.handle.clone(),
            dxf_layer: e.layer.clone(),
            dxf_type: e.entity_type.clone(),
            start_line: e.start_line,
            end_line: e.end_line,
            orig_points_mm: vec![[b[0], b[1]], [b[2], b[3]]],
            orig_attribs: BTreeMap::new(),
        });
    }

    if rooms.len() >= 2 {
        let base_b = rooms[0].1;
        let base_id = &rooms[0].0;
        let _ = writeln!(edl, "  layout Plan {{");
        for (id, b, _) in rooms.iter().skip(1) {
            let dx = b[0] - base_b[0];
            let dy = b[1] - base_b[1];
            let _ = writeln!(edl, "    require {id}.west == {base_id}.west + {dx:.0}mm");
            let _ = writeln!(edl, "    require {id}.south == {base_id}.south + {dy:.0}mm");
        }
        let _ = writeln!(edl, "  }}");
    }

    let _ = writeln!(edl, "  verify {{");
    let _ = writeln!(edl, "    require no_room_overlap");
    let _ = writeln!(edl, "  }}");
    let _ = writeln!(edl, "}}");
    (edl, locked)
}

// ============================================================================
// 4. Non-Destructive Surgical Patch-Back + Revision Clouds + ECN Report
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchChange {
    pub rev_tag: String,
    pub edl_id: String,
    pub dxf_handle: String,
    pub change_kind: String,
    pub before: String,
    pub after: String,
    pub cloud_center_dxf: [f64; 2],
    pub cloud_radius_dxf: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DxfPatchReport {
    pub out_dxf: PathBuf,
    pub redline_report: Option<PathBuf>,
    pub changes: Vec<PatchChange>,
    pub remaining_violations: Vec<String>,
    pub untouched_entities: usize,
}

/// Emit a scalloped AutoCAD revision cloud (`LWPOLYLINE` with bulge `0.45`) + callout text on `EDL_REDLINE_REV`.
fn build_revision_cloud_dxf(cx: f64, cy: f64, radius: f64, label: &str) -> String {
    let mut out = String::new();
    let n = 12_usize;
    let _ = writeln!(
        out,
        "0\nLWPOLYLINE\n8\nEDL_REDLINE_REV\n62\n1\n90\n{n}\n70\n1"
    );
    for i in 0..n {
        let ang = (i as f64 / n as f64) * std::f64::consts::TAU;
        let x = cx + radius * ang.cos();
        let y = cy + radius * ang.sin();
        let _ = writeln!(out, "10\n{x:.3}\n20\n{y:.3}\n42\n0.45");
    }
    let text_h = (radius * 0.25).clamp(150.0, 1200.0);
    let _ = writeln!(
        out,
        "0\nTEXT\n8\nEDL_REDLINE_REV\n62\n1\n10\n{:.3}\n20\n{:.3}\n30\n0.0\n40\n{text_h:.1}\n1\n{label}",
        cx + radius * 1.05,
        cy + radius * 0.45
    );
    out
}

fn rewrite_line_entity(orig_lines: &[String], p0_dxf: [f64; 2], p1_dxf: [f64; 2]) -> Vec<String> {
    let mut out = orig_lines.to_vec();
    let mut i = 0;
    while i + 1 < out.len() {
        match out[i].trim() {
            "10" => out[i + 1] = format!("{:.3}", p0_dxf[0]),
            "20" => out[i + 1] = format!("{:.3}", p0_dxf[1]),
            "11" => out[i + 1] = format!("{:.3}", p1_dxf[0]),
            "21" => out[i + 1] = format!("{:.3}", p1_dxf[1]),
            _ => {}
        }
        i += 2;
    }
    out
}

fn rewrite_lwpolyline_entity(layer: &str, handle: &str, pts_dxf: &[[f64; 2]], closed: bool) -> Vec<String> {
    let mut out = Vec::new();
    out.push("0".into());
    out.push("LWPOLYLINE".into());
    if !handle.starts_with("EDL_H") {
        out.push("5".into());
        out.push(handle.to_string());
    }
    out.push("8".into());
    out.push(layer.to_string());
    out.push("90".into());
    out.push(pts_dxf.len().to_string());
    out.push("70".into());
    out.push(if closed { "1".into() } else { "0".into() });
    for p in pts_dxf {
        out.push("10".into());
        out.push(format!("{:.3}", p[0]));
        out.push("20".into());
        out.push(format!("{:.3}", p[1]));
    }
    out
}

/// Surgically patch `base_dxf` from compiled `ir` using `lockfile`, preserving 100% of untouched entities,
/// and append `EDL_REDLINE_REV` revision clouds + optional Markdown Engineering Change Notice (ECN).
pub fn patch_dxf_from_ir(
    ir: &CanonicalIr,
    base_dxf_path: &Path,
    lock_path: &Path,
    out_dxf_path: &Path,
    redline_report_path: Option<&Path>,
) -> Result<DxfPatchReport, String> {
    let dxf_path = resolve_dxf_input(base_dxf_path)?;
    let raw = fs::read_to_string(&dxf_path)
        .map_err(|e| format!("Failed to read base DXF '{}': {e}", dxf_path.display()))?;
    let lock_text = fs::read_to_string(lock_path)
        .map_err(|e| format!("Failed to read lockfile '{}': {e}", lock_path.display()))?;
    let lock: DxfLockfile =
        serde_json::from_str(&lock_text).map_err(|e| format!("Invalid lockfile JSON: {e}"))?;

    let doc = parse_dxf_document(&raw);
    let mut lines: Vec<String> = raw.lines().map(|l| l.trim_end_matches('\r').to_string()).collect();
    let inv_scale = 1.0 / lock.units_to_mm.max(1e-6);

    let ir_by_id: BTreeMap<&str, &crate::core::ir::EntityIr> =
        ir.entities.iter().map(|e| (e.id.as_str(), e)).collect();

    // Also index SLD sub-objects (`sources`, `buses`, `feeders`, `loads`) inside `sld.model`!
    let mut sld_json_by_id: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    for ent in &ir.entities {
        if ent.kind == "sld.model" {
            if let EntityGeometryIr::Custom { data, .. } = &ent.geometry {
                for arr_key in ["sources", "buses", "feeders", "loads"] {
                    if let Some(arr) = data.get(arr_key).and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                                sld_json_by_id.insert(id.to_string(), item.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    // Collect edits keyed by line replacements (start_line, end_line, replacement_lines)
    let mut range_replacements: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut changes: Vec<PatchChange> = Vec::new();
    let mut rev_seq = 1_usize;
    let mut touched_handles: BTreeSet<String> = BTreeSet::new();

    for le in &lock.entities {
        let ent_opt = ir_by_id.get(le.edl_id.as_str()).copied();
        let sld_opt = sld_json_by_id.get(&le.edl_id);
        if ent_opt.is_none() && sld_opt.is_none() {
            continue;
        }

        let lookup_prop = |key: &str| -> Option<&serde_json::Value> {
            ent_opt
                .and_then(|e| e.props.get(key))
                .or_else(|| sld_opt.and_then(|obj| obj.get(key)))
        };

        // 1. Check attribute/property updates (SLD cables/breakers/ratings, manhole inverts, etc.)
        for (prop_key, (orig_val, val_line, attr_tag)) in &le.orig_attribs {
            let new_val_opt: Option<String> = match prop_key.as_str() {
                "invert_level_m" => lookup_prop("invert_level_m")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.3}")),
                "ground_level_m" => lookup_prop("ground_level_m")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.3}")),
                "cable" => lookup_prop("cable")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                "rating_a" | "breaker_a" => lookup_prop("rating_a")
                    .or_else(|| lookup_prop("breaker_a"))
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.0}")),
                "incomer_a" => lookup_prop("incomer_a")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.0}")),
                "icu_ka" => lookup_prop("icu_ka")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.0}")),
                "length_m" => lookup_prop("length_m")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.1}")),
                "rating_kva" => lookup_prop("rating_kva")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.0}")),
                "power_kw" => lookup_prop("power_kw")
                    .and_then(|v| v.as_f64())
                    .map(|v| format!("{v:.1}")),
                _ => None,
            };

            if let Some(new_val) = new_val_opt {
                let changed = match (parse_first_f64(orig_val), parse_first_f64(&new_val)) {
                    (Some(a), Some(b)) if prop_key != "cable" => (a - b).abs() > 1e-3,
                    _ => orig_val.trim() != new_val.trim(),
                };
                if changed && *val_line < lines.len() {
                    lines[*val_line] = new_val.clone();
                    touched_handles.insert(le.dxf_handle.clone());
                    let c = le.orig_points_mm.first().copied().unwrap_or([0.0, 0.0]);
                    let rev_tag = format!("REV-{rev_seq:02}");
                    rev_seq += 1;
                    changes.push(PatchChange {
                        rev_tag,
                        edl_id: le.edl_id.clone(),
                        dxf_handle: le.dxf_handle.clone(),
                        change_kind: format!("ATTRIB:{attr_tag}"),
                        before: orig_val.clone(),
                        after: new_val,
                        cloud_center_dxf: [c[0] * inv_scale, c[1] * inv_scale],
                        cloud_radius_dxf: (2000.0 * inv_scale).max(1.5),
                    });
                }
            }
        }

        // 2. Check geometry coordinate changes (LINE / LWPOLYLINE / Rect)
        let new_pts_mm: Option<(Vec<[f64; 2]>, bool)> = ent_opt.and_then(|ent| match &ent.geometry {
            EntityGeometryIr::Custom { shape, data } if shape == "segment" => {
                if let (Some(p0), Some(p1)) = (data.get("p0"), data.get("p1")) {
                    Some((
                        vec![
                            [p0[0].as_f64().unwrap_or(0.0), p0[1].as_f64().unwrap_or(0.0)],
                            [p1[0].as_f64().unwrap_or(0.0), p1[1].as_f64().unwrap_or(0.0)],
                        ],
                        false,
                    ))
                } else {
                    None
                }
            }
            EntityGeometryIr::Custom { shape, data } if shape == "polyline" => {
                data.get("points").and_then(|v| v.as_array()).map(|arr| {
                    (
                        arr.iter()
                            .filter_map(|p| Some([p.get(0)?.as_f64()?, p.get(1)?.as_f64()?]))
                            .collect(),
                        false,
                    )
                })
            }
            EntityGeometryIr::Rect { min, max, .. } if le.dxf_type == "LWPOLYLINE" => Some((
                vec![
                    [min[0], min[1]],
                    [max[0], min[1]],
                    [max[0], max[1]],
                    [min[0], max[1]],
                ],
                true,
            )),
            _ => None,
        });

        if let Some((new_pts, closed)) = new_pts_mm {
            let geom_changed = new_pts.len() != le.orig_points_mm.len()
                || new_pts
                    .iter()
                    .zip(le.orig_points_mm.iter())
                    .any(|(a, b)| dist2(*a, *b) > 0.5);
            if geom_changed && le.end_line <= lines.len() && le.start_line < le.end_line {
                let dxf_pts: Vec<[f64; 2]> = new_pts
                    .iter()
                    .map(|p| [p[0] * inv_scale, p[1] * inv_scale])
                    .collect();
                let replacement = if le.dxf_type == "LINE" && dxf_pts.len() == 2 {
                    rewrite_line_entity(&lines[le.start_line..le.end_line], dxf_pts[0], dxf_pts[1])
                } else {
                    rewrite_lwpolyline_entity(&le.dxf_layer, &le.dxf_handle, &dxf_pts, closed)
                };
                range_replacements.push((le.start_line, le.end_line, replacement));
                touched_handles.insert(le.dxf_handle.clone());

                let mid = dxf_pts[dxf_pts.len() / 2];
                let rev_tag = format!("REV-{rev_seq:02}");
                rev_seq += 1;
                changes.push(PatchChange {
                    rev_tag,
                    edl_id: le.edl_id.clone(),
                    dxf_handle: le.dxf_handle.clone(),
                    change_kind: format!("GEOMETRY:{}", le.dxf_type),
                    before: format!("{} pts (start {:.2}m, {:.2}m)", le.orig_points_mm.len(), le.orig_points_mm[0][0] / 1000.0, le.orig_points_mm[0][1] / 1000.0),
                    after: format!("{} pts (start {:.2}m, {:.2}m)", new_pts.len(), new_pts[0][0] / 1000.0, new_pts[0][1] / 1000.0),
                    cloud_center_dxf: mid,
                    cloud_radius_dxf: (3500.0 * inv_scale).max(2.5),
                });
            }
        }
    }

    // Build redline revision clouds to inject right before ENTITIES ENDSEC
    let mut redline_snippet = String::new();
    for ch in &changes {
        let lbl = format!("{}: {} ({} -> {})", ch.rev_tag, ch.edl_id, ch.before, ch.after);
        redline_snippet.push_str(&build_revision_cloud_dxf(
            ch.cloud_center_dxf[0],
            ch.cloud_center_dxf[1],
            ch.cloud_radius_dxf,
            &lbl,
        ));
    }

    // Also collect remaining violations for ECN report
    let remaining_violations: Vec<String> = ir
        .evidence
        .iter()
        .filter(|e| e.status == VerificationStatus::Violated)
        .map(|e| format!("{}: {}", e.check_id, e.details))
        .collect();

    // Inject EDL_REDLINE_REV layer in TABLES if absent
    let has_redline_layer = doc
        .layers
        .iter()
        .any(|l| l.name.eq_ignore_ascii_case("EDL_REDLINE_REV"));

    // Apply edits from bottom of file upward so line indices never shift!
    if let Some(endsec) = doc.entities_endsec_line {
        if !redline_snippet.is_empty() {
            let red_lines: Vec<String> = redline_snippet.lines().map(|s| s.to_string()).collect();
            range_replacements.push((endsec, endsec, red_lines));
        }
    }
    if !has_redline_layer && !redline_snippet.is_empty() {
        if let Some(endtab) = doc.layer_endtab_line {
            let layer_def: Vec<String> = vec![
                "0".into(),
                "LAYER".into(),
                "2".into(),
                "EDL_REDLINE_REV".into(),
                "70".into(),
                "0".into(),
                "62".into(),
                "1".into(),
                "6".into(),
                "CONTINUOUS".into(),
            ];
            range_replacements.push((endtab, endtab, layer_def));
        }
    }

    range_replacements.sort_by(|a, b| b.0.cmp(&a.0));
    for (s_line, e_line, repl) in range_replacements {
        lines.splice(s_line..e_line, repl);
    }

    let patched_text = lines.join("\n") + "\n";
    if let Some(parent) = out_dxf_path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(out_dxf_path, patched_text)
        .map_err(|e| format!("Failed to write patched DXF '{}': {e}", out_dxf_path.display()))?;

    let untouched_entities = doc.entities.len().saturating_sub(touched_handles.len());

    // Write Markdown Engineering Change Notice (ECN) if requested
    if let Some(rp) = redline_report_path {
        let mut md = String::new();
        let _ = writeln!(md, "# EDL Engineering Change Notice (ECN) — {}", ir.project.name);
        let _ = writeln!(md);
        let _ = writeln!(md, "- **Base AutoCAD DXF:** `{}`", base_dxf_path.display());
        let _ = writeln!(md, "- **Patched AutoCAD DXF:** `{}`", out_dxf_path.display());
        let _ = writeln!(md, "- **Domain:** `{}`", ir.project.domain);
        let _ = writeln!(
            md,
            "- **Preservation:** `{untouched_entities}/{}` original DXF entities preserved byte-for-byte untouched",
            doc.entities.len()
        );
        let _ = writeln!(md, "- **Revision Clouds Added (`EDL_REDLINE_REV`):** {}", changes.len());
        let _ = writeln!(md);
        let _ = writeln!(md, "## Surgical Changes Applied");
        let _ = writeln!(md);
        let _ = writeln!(md, "| Rev | Entity | DXF Handle | Change | Before | After |");
        let _ = writeln!(md, "|---|---|---|---|---|---|");
        for ch in &changes {
            let _ = writeln!(
                md,
                "| `{}` | `{}` | `{}` | `{}` | `{}` | `{}` |",
                ch.rev_tag, ch.edl_id, ch.dxf_handle, ch.change_kind, ch.before, ch.after
            );
        }
        let _ = writeln!(md);
        let _ = writeln!(md, "## Verification Evidence Ledger");
        let _ = writeln!(md);
        let _ = writeln!(md, "| Check | Status | Details |");
        let _ = writeln!(md, "|---|---|---|");
        for ev in &ir.evidence {
            let _ = writeln!(md, "| `{}` | `{:?}` | {} |", ev.check_id, ev.status, ev.details);
        }
        fs::write(rp, md).map_err(|e| format!("Failed to write ECN report '{}': {e}", rp.display()))?;
    }

    Ok(DxfPatchReport {
        out_dxf: out_dxf_path.to_path_buf(),
        redline_report: redline_report_path.map(|p| p.to_path_buf()),
        changes,
        remaining_violations,
        untouched_entities,
    })
}
