//! 2D Site Civil & Industrial Infrastructure (`civil`) compiler & deterministic verifier (v3.7.0).

use crate::core::geom::{Point2, Rect2};
use crate::core::ir::*;
use crate::core::span::{Diagnostic, Severity, Span};
use crate::syntax::ast::ProjectAst;
use crate::syntax::ext::{ExtNode, ExtValue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundaryEdge {
    pub id: String,
    pub p0: Point2,
    pub p1: Point2,
    pub dxf_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackRail {
    pub id: String,
    pub p0: Point2,
    pub p1: Point2,
    pub gauge_pair: Option<String>,
    pub target_gauge_mm: Option<f64>,
    pub max_gauge_tol_mm: f64,
    pub min_boundary_setback_mm: Option<f64>,
    pub buffer_end_margin_mm: f64,
    pub wheel_load_kn: Option<f64>,
    pub dxf_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CableTrench {
    pub id: String,
    pub points: Vec<Point2>,
    pub voltage_kv: f64,
    pub cable_od_mm: f64,
    pub min_bend_mult: f64,
    pub ducts: usize,
    pub duct_diameter_mm: f64,
    pub cables_per_duct: usize,
    pub burial_depth_mm: f64,
    pub min_utility_sep_mm: f64,
    pub dxf_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manhole {
    pub id: String,
    pub pos: Point2,
    pub invert_level_mm: f64,
    pub ground_level_mm: f64,
    pub diameter_mm: f64,
    pub kind: String,
    pub dxf_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrainPipe {
    pub id: String,
    pub from_pit: String,
    pub to_pit: String,
    pub diameter_mm: f64,
    pub min_slope_pct: f64,
    pub min_cover_mm: f64,
    pub material: String,
    pub dxf_handle: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClearanceZone {
    pub id: String,
    pub rect: Rect2,
    pub kind: String,
    pub min_clear_mm: f64,
    pub dxf_handle: Option<String>,
}

fn parse_point2(val: &ExtValue) -> Option<Point2> {
    match val {
        ExtValue::Tuple(items) | ExtValue::List(items) if items.len() >= 2 => {
            let x = items[0].as_mm().or_else(|| items[0].as_f64())?;
            let y = items[1].as_mm().or_else(|| items[1].as_f64())?;
            Some(Point2::new(x, y))
        }
        _ => None,
    }
}

fn parse_points(val: &ExtValue) -> Vec<Point2> {
    match val {
        ExtValue::List(items) => items.iter().filter_map(parse_point2).collect(),
        _ => Vec::new(),
    }
}

fn parse_rect2(val: &ExtValue) -> Option<Rect2> {
    match val {
        ExtValue::Tuple(items) | ExtValue::List(items) if items.len() >= 4 => {
            let x0 = items[0].as_mm().or_else(|| items[0].as_f64())?;
            let y0 = items[1].as_mm().or_else(|| items[1].as_f64())?;
            let x1 = items[2].as_mm().or_else(|| items[2].as_f64())?;
            let y1 = items[3].as_mm().or_else(|| items[3].as_f64())?;
            Some(Rect2::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
        }
        _ => None,
    }
}

fn dxf_handle_of(node: &ExtNode) -> Option<String> {
    node.ident("dxf_handle").map(|s| s.to_string())
}

fn seg_len(a: Point2, b: Point2) -> f64 {
    ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt()
}

pub fn point_to_segment_dist(p: Point2, a: Point2, b: Point2) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-9 {
        return seg_len(p, a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len_sq).clamp(0.0, 1.0);
    let proj = Point2::new(a.x + t * dx, a.y + t * dy);
    seg_len(p, proj)
}

fn orient(a: Point2, b: Point2, c: Point2) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn segments_intersect(a0: Point2, a1: Point2, b0: Point2, b1: Point2) -> bool {
    let o1 = orient(a0, a1, b0);
    let o2 = orient(a0, a1, b1);
    let o3 = orient(b0, b1, a0);
    let o4 = orient(b0, b1, a1);
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }
    point_to_segment_dist(b0, a0, a1) < 1e-6
        || point_to_segment_dist(b1, a0, a1) < 1e-6
        || point_to_segment_dist(a0, b0, b1) < 1e-6
        || point_to_segment_dist(a1, b0, b1) < 1e-6
}

pub fn segment_to_segment_dist(a0: Point2, a1: Point2, b0: Point2, b1: Point2) -> f64 {
    if segments_intersect(a0, a1, b0, b1) {
        return 0.0;
    }
    point_to_segment_dist(a0, b0, b1)
        .min(point_to_segment_dist(a1, b0, b1))
        .min(point_to_segment_dist(b0, a0, a1))
        .min(point_to_segment_dist(b1, a0, a1))
}

fn segment_intersects_rect(a: Point2, b: Point2, r: Rect2) -> bool {
    let inside = |p: Point2| {
        p.x > r.min_x + 1e-3 && p.x < r.max_x - 1e-3 && p.y > r.min_y + 1e-3 && p.y < r.max_y - 1e-3
    };
    if inside(a) || inside(b) {
        return true;
    }
    let bl = Point2::new(r.min_x, r.min_y);
    let br = Point2::new(r.max_x, r.min_y);
    let tr = Point2::new(r.max_x, r.max_y);
    let tl = Point2::new(r.min_x, r.max_y);
    segments_intersect(a, b, bl, br)
        || segments_intersect(a, b, br, tr)
        || segments_intersect(a, b, tr, tl)
        || segments_intersect(a, b, tl, bl)
}

pub fn compile_civil_works(ast: &ProjectAst) -> CanonicalIr {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut boundaries: Vec<BoundaryEdge> = Vec::new();
    let mut tracks: Vec<TrackRail> = Vec::new();
    let mut trenches: Vec<CableTrench> = Vec::new();
    let mut manholes: BTreeMap<String, Manhole> = BTreeMap::new();
    let mut drains: Vec<DrainPipe> = Vec::new();
    let mut zones: Vec<ClearanceZone> = Vec::new();
    let mut block_span = Span::new(&ast.span.file, 1, 1, 1, 1);

    for ext in &ast.extensions {
        if ext.keyword != "civil_works" {
            continue;
        }
        block_span = ext.span.clone();
        match ext.parse_tree() {
            Ok(root) => {
                for ch in &root.children {
                    let id = ch.name.clone().unwrap_or_else(|| ch.kind.clone());
                    match ch.kind.as_str() {
                        "boundary_edge" => {
                            let p0 = ch.prop("from").and_then(parse_point2).unwrap_or(Point2::new(0.0, 0.0));
                            let p1 = ch.prop("to").and_then(parse_point2).unwrap_or(Point2::new(100_000.0, 0.0));
                            boundaries.push(BoundaryEdge {
                                id,
                                p0,
                                p1,
                                dxf_handle: dxf_handle_of(ch),
                            });
                        }
                        "track_rail" => {
                            let p0 = ch.prop("from").and_then(parse_point2).unwrap_or(Point2::new(0.0, 0.0));
                            let p1 = ch.prop("to").and_then(parse_point2).unwrap_or(Point2::new(100_000.0, 0.0));
                            tracks.push(TrackRail {
                                id,
                                p0,
                                p1,
                                gauge_pair: ch.ident("gauge_pair").map(|s| s.to_string()),
                                target_gauge_mm: ch.mm("target_gauge"),
                                max_gauge_tol_mm: ch.mm("max_gauge_tol").unwrap_or(10.0),
                                min_boundary_setback_mm: ch.mm("min_setback"),
                                buffer_end_margin_mm: ch.mm("buffer_end_margin").unwrap_or(3000.0),
                                wheel_load_kn: ch.num("wheel_load_kn").or_else(|| ch.num("wheel_load")),
                                dxf_handle: dxf_handle_of(ch),
                            });
                        }
                        "cable_trench" => {
                            let points = ch.prop("points").map(parse_points).unwrap_or_default();
                            trenches.push(CableTrench {
                                id,
                                points,
                                voltage_kv: ch.num("voltage_kv").unwrap_or(11.0),
                                cable_od_mm: ch.mm("cable_od").unwrap_or(75.0),
                                min_bend_mult: ch.num("min_bend_mult").unwrap_or(15.0),
                                ducts: ch.num("ducts").unwrap_or(4.0).max(1.0) as usize,
                                duct_diameter_mm: ch.mm("duct_diameter").unwrap_or(160.0),
                                cables_per_duct: ch.num("cables_per_duct").unwrap_or(1.0).max(1.0) as usize,
                                burial_depth_mm: ch.mm("burial_depth").unwrap_or(1000.0),
                                min_utility_sep_mm: ch.mm("min_utility_sep").unwrap_or(1000.0),
                                dxf_handle: dxf_handle_of(ch),
                            });
                        }
                        "manhole" => {
                            let pos = ch.prop("at").and_then(parse_point2).unwrap_or(Point2::new(0.0, 0.0));
                            let invert_level_mm = ch.mm("invert_level").unwrap_or(1500.0);
                            let ground_level_mm = ch.mm("ground_level").unwrap_or(3500.0);
                            let diameter_mm = ch.mm("diameter").unwrap_or(1200.0);
                            let kind = ch.ident("kind").unwrap_or("stormwater").to_string();
                            manholes.insert(
                                id.clone(),
                                Manhole {
                                    id,
                                    pos,
                                    invert_level_mm,
                                    ground_level_mm,
                                    diameter_mm,
                                    kind,
                                    dxf_handle: dxf_handle_of(ch),
                                },
                            );
                        }
                        "drain_pipe" => {
                            let from_pit = ch.ident("from_pit").unwrap_or("").to_string();
                            let to_pit = ch.ident("to_pit").unwrap_or("").to_string();
                            let diameter_mm = ch.mm("diameter").unwrap_or(450.0);
                            let min_slope_pct = ch.num("min_slope_pct").or_else(|| ch.num("min_slope")).unwrap_or(0.5);
                            let min_cover_mm = ch.mm("min_cover").unwrap_or(600.0);
                            let material = ch.ident("material").unwrap_or("HDPE").to_string();
                            drains.push(DrainPipe {
                                id,
                                from_pit,
                                to_pit,
                                diameter_mm,
                                min_slope_pct,
                                min_cover_mm,
                                material,
                                dxf_handle: dxf_handle_of(ch),
                            });
                        }
                        "clearance_zone" => {
                            if let Some(rect) = ch.prop("rect").and_then(parse_rect2) {
                                zones.push(ClearanceZone {
                                    id,
                                    rect,
                                    kind: ch.ident("kind").unwrap_or("switchgear_front").to_string(),
                                    min_clear_mm: ch.mm("min_clear").unwrap_or(1500.0),
                                    dxf_handle: dxf_handle_of(ch),
                                });
                            }
                        }
                        other => {
                            let mut d = Diagnostic::warning(
                                "W_CIVIL_UNKNOWN_BLOCK",
                                "civil",
                                format!("Unrecognized civil_works item '{other}'"),
                                Some(ch.span.clone()),
                            );
                            d.suggestion = Some(
                                "Supported blocks: boundary_edge, track_rail, cable_trench, manhole, drain_pipe, clearance_zone"
                                    .to_string(),
                            );
                            diagnostics.push(d);
                        }
                    }
                }
            }
            Err(d) => diagnostics.push(d),
        }
    }

    let mut entities: Vec<EntityIr> = Vec::new();
    let mut evidence: Vec<EvidenceRecord> = Vec::new();
    let mut relations: Vec<RelationIr> = Vec::new();

    for b in &boundaries {
        let mut props = BTreeMap::new();
        props.insert("length_m".into(), serde_json::json!((seg_len(b.p0, b.p1) / 1000.0 * 100.0).round() / 100.0));
        if let Some(h) = &b.dxf_handle {
            props.insert("dxf_handle".into(), serde_json::json!(h));
        }
        entities.push(EntityIr {
            id: b.id.clone(),
            kind: "civil.boundary_edge".into(),
            frame: "Site".into(),
            span: Some(block_span.clone()),
            provenance: None,
            props,
            geometry: EntityGeometryIr::Custom {
                shape: "segment".into(),
                data: serde_json::json!({ "p0": [b.p0.x, b.p0.y], "p1": [b.p1.x, b.p1.y] }),
            },
        });
    }

    for r in &tracks {
        let mut props = BTreeMap::new();
        props.insert("length_m".into(), serde_json::json!((seg_len(r.p0, r.p1) / 1000.0 * 100.0).round() / 100.0));
        if let Some(gp) = &r.gauge_pair {
            props.insert("gauge_pair".into(), serde_json::json!(gp));
        }
        if let Some(tg) = r.target_gauge_mm {
            props.insert("target_gauge_mm".into(), serde_json::json!(tg));
        }
        if let Some(wl) = r.wheel_load_kn {
            props.insert("wheel_load_kn".into(), serde_json::json!(wl));
        }
        if let Some(h) = &r.dxf_handle {
            props.insert("dxf_handle".into(), serde_json::json!(h));
        }
        entities.push(EntityIr {
            id: r.id.clone(),
            kind: "civil.track_rail".into(),
            frame: "Site".into(),
            span: Some(block_span.clone()),
            provenance: None,
            props,
            geometry: EntityGeometryIr::Custom {
                shape: "segment".into(),
                data: serde_json::json!({ "p0": [r.p0.x, r.p0.y], "p1": [r.p1.x, r.p1.y] }),
            },
        });
    }

    for t in &trenches {
        let total_len: f64 = t.points.windows(2).map(|w| seg_len(w[0], w[1])).sum();
        let duct_fill_pct = (t.cables_per_duct as f64 * (t.cable_od_mm / t.duct_diameter_mm).powi(2)) * 100.0;
        let mut props = BTreeMap::new();
        props.insert("voltage_kv".into(), serde_json::json!(t.voltage_kv));
        props.insert("length_m".into(), serde_json::json!((total_len / 1000.0 * 100.0).round() / 100.0));
        props.insert("ducts".into(), serde_json::json!(t.ducts));
        props.insert("duct_diameter_mm".into(), serde_json::json!(t.duct_diameter_mm));
        props.insert("cable_od_mm".into(), serde_json::json!(t.cable_od_mm));
        props.insert("duct_fill_pct".into(), serde_json::json!((duct_fill_pct * 10.0).round() / 10.0));
        props.insert("burial_depth_mm".into(), serde_json::json!(t.burial_depth_mm));
        props.insert("min_utility_sep_mm".into(), serde_json::json!(t.min_utility_sep_mm));
        if let Some(h) = &t.dxf_handle {
            props.insert("dxf_handle".into(), serde_json::json!(h));
        }
        entities.push(EntityIr {
            id: t.id.clone(),
            kind: "civil.cable_trench".into(),
            frame: "Site".into(),
            span: Some(block_span.clone()),
            provenance: None,
            props,
            geometry: EntityGeometryIr::Custom {
                shape: "polyline".into(),
                data: serde_json::json!({
                    "points": t.points.iter().map(|p| [p.x, p.y]).collect::<Vec<_>>()
                }),
            },
        });
    }

    for mh in manholes.values() {
        let mut props = BTreeMap::new();
        props.insert("kind".into(), serde_json::json!(mh.kind));
        props.insert("invert_level_m".into(), serde_json::json!((mh.invert_level_mm / 1000.0 * 1000.0).round() / 1000.0));
        props.insert("ground_level_m".into(), serde_json::json!((mh.ground_level_mm / 1000.0 * 1000.0).round() / 1000.0));
        props.insert("diameter_mm".into(), serde_json::json!(mh.diameter_mm));
        if let Some(h) = &mh.dxf_handle {
            props.insert("dxf_handle".into(), serde_json::json!(h));
        }
        entities.push(EntityIr {
            id: mh.id.clone(),
            kind: "civil.manhole".into(),
            frame: "Site".into(),
            span: Some(block_span.clone()),
            provenance: None,
            props,
            geometry: EntityGeometryIr::Custom {
                shape: "circle".into(),
                data: serde_json::json!({
                    "center": [mh.pos.x, mh.pos.y],
                    "radius_mm": mh.diameter_mm / 2.0
                }),
            },
        });
    }

    for dp in &drains {
        let mut props = BTreeMap::new();
        props.insert("from_pit".into(), serde_json::json!(dp.from_pit));
        props.insert("to_pit".into(), serde_json::json!(dp.to_pit));
        props.insert("diameter_mm".into(), serde_json::json!(dp.diameter_mm));
        props.insert("min_slope_pct".into(), serde_json::json!(dp.min_slope_pct));
        props.insert("material".into(), serde_json::json!(dp.material));
        if let Some(h) = &dp.dxf_handle {
            props.insert("dxf_handle".into(), serde_json::json!(h));
        }
        let geom = if let (Some(a), Some(b)) = (manholes.get(&dp.from_pit), manholes.get(&dp.to_pit)) {
            let len_mm = seg_len(a.pos, b.pos);
            let fall_mm = a.invert_level_mm - b.invert_level_mm;
            let slope_pct = if len_mm > 1.0 { (fall_mm / len_mm) * 100.0 } else { 0.0 };
            props.insert("length_m".into(), serde_json::json!((len_mm / 1000.0 * 100.0).round() / 100.0));
            props.insert("slope_pct".into(), serde_json::json!((slope_pct * 1000.0).round() / 1000.0));
            relations.push(RelationIr {
                id: format!("rel_{}", dp.id),
                kind: "civil.drain_run".into(),
                hierarchy: Vec::new(),
                connects: vec![dp.from_pit.clone(), dp.to_pit.clone()],
                driven_voltage_v: None,
                is_ground: false,
                span: None,
            });
            EntityGeometryIr::Custom {
                shape: "segment".into(),
                data: serde_json::json!({ "p0": [a.pos.x, a.pos.y], "p1": [b.pos.x, b.pos.y] }),
            }
        } else {
            EntityGeometryIr::Custom {
                shape: "unresolved".into(),
                data: serde_json::json!({}),
            }
        };
        entities.push(EntityIr {
            id: dp.id.clone(),
            kind: "civil.drain_pipe".into(),
            frame: "Site".into(),
            span: Some(block_span.clone()),
            provenance: None,
            props,
            geometry: geom,
        });
    }

    for z in &zones {
        let mut props = BTreeMap::new();
        props.insert("kind".into(), serde_json::json!(z.kind));
        props.insert("min_clear_mm".into(), serde_json::json!(z.min_clear_mm));
        props.insert("width_mm".into(), serde_json::json!(z.rect.width()));
        props.insert("depth_mm".into(), serde_json::json!(z.rect.depth()));
        if let Some(h) = &z.dxf_handle {
            props.insert("dxf_handle".into(), serde_json::json!(h));
        }
        entities.push(EntityIr {
            id: z.id.clone(),
            kind: "civil.clearance_zone".into(),
            frame: "Site".into(),
            span: Some(block_span.clone()),
            provenance: None,
            props,
            geometry: EntityGeometryIr::Rect {
                min: [z.rect.min_x, z.rect.min_y],
                max: [z.rect.max_x, z.rect.max_y],
                width_mm: z.rect.width(),
                depth_mm: z.rect.depth(),
                area_m2: z.rect.area_m2(),
                notch_rect: None,
            },
        });
    }

    // Reject empty civil_works blocks (prevent vacuous passes!)
    if entities.is_empty() {
        diagnostics.push(Diagnostic::error(
            "E_CIVIL_EMPTY",
            "civil",
            "civil_works block contains 0 entities; cannot pass verification vacuously",
            Some(block_span.clone()),
        ));
    }

    let mut push_err = |code: &str, msg: String, hint: &str| {
        let mut d = Diagnostic::error(code, "civil", msg, Some(block_span.clone()));
        d.suggestion = Some(hint.to_string());
        diagnostics.push(d);
    };
    let mut fix_seq: usize = 1;
    let mut next_fix = |desc: String| -> RepairSuggestion {
        let id = fix_seq;
        fix_seq += 1;
        RepairSuggestion {
            fix_id: id,
            description: desc,
            auto_fixable: true,
        }
    };

    // C1: Track Gauge & Parallelism
    let track_by_id: BTreeMap<&str, &TrackRail> = tracks.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut c1_errs: Vec<String> = Vec::new();
    let mut c1_subjects: Vec<String> = Vec::new();
    let mut c1_repairs: Vec<RepairSuggestion> = Vec::new();
    for r in &tracks {
        if let (Some(pair_id), Some(target_mm)) = (&r.gauge_pair, r.target_gauge_mm) {
            c1_subjects.push(r.id.clone());
            if let Some(other) = track_by_id.get(pair_id.as_str()) {
                let v1 = (r.p1.x - r.p0.x, r.p1.y - r.p0.y);
                let v2 = (other.p1.x - other.p0.x, other.p1.y - other.p0.y);
                let l1 = (v1.0 * v1.0 + v1.1 * v1.1).sqrt().max(1e-6);
                let l2 = (v2.0 * v2.0 + v2.1 * v2.1).sqrt().max(1e-6);
                let cross_sin = ((v1.0 * v2.1 - v1.1 * v2.0) / (l1 * l2)).abs();
                let angle_deg = cross_sin.min(1.0).asin().to_degrees();
                if angle_deg > 0.05 {
                    c1_errs.push(format!(
                        "Track '{}' and '{}' are out of parallel by {:.3} deg (max 0.05 deg)",
                        r.id, other.id, angle_deg
                    ));
                }
                let d0 = point_to_segment_dist(r.p0, other.p0, other.p1);
                let d1 = point_to_segment_dist(r.p1, other.p0, other.p1);
                let actual_mm = 0.5 * (d0 + d1);
                let err_mm = (actual_mm - target_mm).abs();
                let spread_mm = (d0 - d1).abs();
                if err_mm > r.max_gauge_tol_mm || spread_mm > r.max_gauge_tol_mm {
                    c1_errs.push(format!(
                        "Track pair '{}'-'{}' gauge {:.1} mm (end spread {:.1} mm) deviates from target {:.1} mm by {:.1} mm (tol {:.1} mm)",
                        r.id, other.id, actual_mm, spread_mm, target_mm, err_mm, r.max_gauge_tol_mm
                    ));
                    c1_repairs.push(next_fix(format!(
                        "Shift track '{}' so perpendicular distance to '{}' equals {:.3} m",
                        r.id,
                        other.id,
                        target_mm / 1000.0
                    )));
                }
            } else {
                c1_errs.push(format!("Track '{}' references unknown gauge_pair '{}'", r.id, pair_id));
            }
        }
    }
    if !c1_subjects.is_empty() {
        let ok = c1_errs.is_empty();
        for m in &c1_errs {
            push_err(
                "E_CIVIL_TRACK_GAUGE",
                m.clone(),
                "Align paired tracks parallel at exact target gauge.",
            );
        }
        evidence.push(EvidenceRecord {
            check_id: "C1_track_gauge_and_parallelism".into(),
            status: if ok { VerificationStatus::ExactlyChecked } else { VerificationStatus::Violated },
            method: "exact_2d_track_geometry".into(),
            tolerance_mm: Some(10.0),
            subjects: c1_subjects,
            details: if ok {
                "All paired tracks are parallel and within gauge tolerance.".into()
            } else {
                c1_errs.join("; ")
            },
            repair_suggestions: c1_repairs,
        });
    }

    // C2: Boundary Setback Clearance
    let mut c2_errs: Vec<String> = Vec::new();
    let mut c2_subjects: Vec<String> = Vec::new();
    let mut c2_repairs: Vec<RepairSuggestion> = Vec::new();
    for r in &tracks {
        if let Some(min_sb) = r.min_boundary_setback_mm {
            c2_subjects.push(r.id.clone());
            if boundaries.is_empty() {
                c2_errs.push(format!(
                    "Track '{}' requires min_setback {:.2} m but no boundary_edge declared",
                    r.id,
                    min_sb / 1000.0
                ));
            } else {
                let min_d = boundaries
                    .iter()
                    .map(|q| segment_to_segment_dist(r.p0, r.p1, q.p0, q.p1))
                    .fold(f64::INFINITY, f64::min);
                if min_d + 1e-3 < min_sb {
                    let delta = min_sb - min_d;
                    c2_errs.push(format!(
                        "Track '{}' boundary setback is {:.2} m (< required {:.2} m; shortfall {:.0} mm)",
                        r.id,
                        min_d / 1000.0,
                        min_sb / 1000.0,
                        delta
                    ));
                    c2_repairs.push(next_fix(format!(
                        "Shift track '{}' inward by {:.0} mm to satisfy {:.2} m boundary setback",
                        r.id,
                        delta,
                        min_sb / 1000.0
                    )));
                }
            }
        }
    }
    if !c2_subjects.is_empty() {
        let ok = c2_errs.is_empty();
        for m in &c2_errs {
            push_err(
                "E_CIVIL_BOUNDARY_SETBACK",
                m.clone(),
                "Move track inward (and paired track by the same offset to maintain gauge).",
            );
        }
        evidence.push(EvidenceRecord {
            check_id: "C2_boundary_setback_clearance".into(),
            status: if ok { VerificationStatus::ExactlyChecked } else { VerificationStatus::Violated },
            method: "exact_2d_segment_distance".into(),
            tolerance_mm: Some(1.0),
            subjects: c2_subjects,
            details: if ok {
                "All alignments meet minimum boundary setback clearances.".into()
            } else {
                c2_errs.join("; ")
            },
            repair_suggestions: c2_repairs,
        });
    }

    // C3: Cable Trench Burial Depth, Duct Fill & Bend Geometry
    let mut c3_errs: Vec<String> = Vec::new();
    let mut c3_subjects: Vec<String> = Vec::new();
    let mut c3_repairs: Vec<RepairSuggestion> = Vec::new();
    for t in &trenches {
        c3_subjects.push(t.id.clone());
        let min_depth = if t.voltage_kv >= 1.0 { 800.0 } else { 600.0 };
        if t.burial_depth_mm + 1e-3 < min_depth {
            c3_errs.push(format!(
                "Cable trench '{}' ({:.1} kV) burial depth {:.0} mm < minimum {:.0} mm",
                t.id, t.voltage_kv, t.burial_depth_mm, min_depth
            ));
            c3_repairs.push(next_fix(format!(
                "Increase burial_depth of '{}' to >= {:.0} mm",
                t.id, min_depth
            )));
        }
        let fill_pct = (t.cables_per_duct as f64 * (t.cable_od_mm / t.duct_diameter_mm).powi(2)) * 100.0;
        let max_fill = if t.cables_per_duct == 1 { 53.0 } else { 40.0 };
        if fill_pct > max_fill {
            c3_errs.push(format!(
                "Cable trench '{}' duct fill is {:.1}% (> {:.0}% limit for {} cable(s) of OD {:.0}mm in {:.0}mm duct)",
                t.id, fill_pct, max_fill, t.cables_per_duct, t.cable_od_mm, t.duct_diameter_mm
            ));
            let min_duct = (t.cable_od_mm * ((t.cables_per_duct as f64 * 100.0) / max_fill).sqrt()).ceil();
            c3_repairs.push(next_fix(format!(
                "Upsize duct_diameter on '{}' to >= {:.0} mm",
                t.id, min_duct
            )));
        }
        let min_bend_r = t.cable_od_mm * t.min_bend_mult;
        for w in t.points.windows(3) {
            let v1 = (w[0].x - w[1].x, w[0].y - w[1].y);
            let v2 = (w[2].x - w[1].x, w[2].y - w[1].y);
            let l1 = (v1.0 * v1.0 + v1.1 * v1.1).sqrt();
            let l2 = (v2.0 * v2.0 + v2.1 * v2.1).sqrt();
            if l1 > 1.0 && l2 > 1.0 {
                let cos_th = ((v1.0 * v2.0 + v1.1 * v2.1) / (l1 * l2)).clamp(-1.0, 1.0);
                let interior_deg = cos_th.acos().to_degrees();
                if interior_deg < 85.0 {
                    c3_errs.push(format!(
                        "Cable trench '{}' has acute bend {:.1} deg at ({:.2}m, {:.2}m); MV cable requires >= 90 deg swept radius >= {:.2} m",
                        t.id, interior_deg, w[1].x / 1000.0, w[1].y / 1000.0, min_bend_r / 1000.0
                    ));
                }
            }
        }
    }
    if !c3_subjects.is_empty() {
        let ok = c3_errs.is_empty();
        for m in &c3_errs {
            push_err(
                "E_CIVIL_TRENCH_SPEC",
                m.clone(),
                "Verify burial depth (>=800mm MV), duct fill ratio, and smooth >=90 deg bends.",
            );
        }
        evidence.push(EvidenceRecord {
            check_id: "C3_cable_trench_bend_and_duct_fill".into(),
            status: if ok { VerificationStatus::ExactlyChecked } else { VerificationStatus::Violated },
            method: "exact_duct_fill_and_polyline_bend".into(),
            tolerance_mm: Some(1.0),
            subjects: c3_subjects,
            details: if ok {
                "All cable trenches satisfy burial depth, duct fill ratio, and minimum bend geometry.".into()
            } else {
                c3_errs.join("; ")
            },
            repair_suggestions: c3_repairs,
        });
    }

    // C4: Underground Utility Clash & Separation
    let mut c4_errs: Vec<String> = Vec::new();
    let mut c4_subjects: Vec<String> = Vec::new();
    let mut c4_repairs: Vec<RepairSuggestion> = Vec::new();
    if !trenches.is_empty() && !drains.is_empty() {
        for t in &trenches {
            c4_subjects.push(t.id.clone());
            for dp in &drains {
                if let (Some(a), Some(b)) = (manholes.get(&dp.from_pit), manholes.get(&dp.to_pit)) {
                    let mut min_d = f64::INFINITY;
                    for w in t.points.windows(2) {
                        min_d = min_d.min(segment_to_segment_dist(w[0], w[1], a.pos, b.pos));
                    }
                    if min_d + 1e-3 < t.min_utility_sep_mm {
                        let shortfall = t.min_utility_sep_mm - min_d;
                        c4_errs.push(format!(
                            "Power trench '{}' ({:.1} kV) passes {:.2} m from drain pipe '{}' (< required {:.2} m separation)",
                            t.id,
                            t.voltage_kv,
                            min_d / 1000.0,
                            dp.id,
                            t.min_utility_sep_mm / 1000.0
                        ));
                        c4_repairs.push(next_fix(format!(
                            "Reroute trench '{}' at least {:.0} mm further from drain '{}' (target clear >= {:.2} m)",
                            t.id,
                            shortfall,
                            dp.id,
                            t.min_utility_sep_mm / 1000.0
                        )));
                    }
                }
            }
        }
        let ok = c4_errs.is_empty();
        for m in &c4_errs {
            push_err(
                "E_CIVIL_UTILITY_SEPARATION",
                m.clone(),
                "Maintain minimum horizontal separation between MV/LV cable trenches and stormwater/sewer pipes.",
            );
        }
        evidence.push(EvidenceRecord {
            check_id: "C4_utility_clash_separation".into(),
            status: if ok { VerificationStatus::ExactlyChecked } else { VerificationStatus::Violated },
            method: "exact_2d_segment_clearance".into(),
            tolerance_mm: Some(1.0),
            subjects: c4_subjects,
            details: if ok {
                "All underground power cable trenches maintain required horizontal separation from drainage pipes.".into()
            } else {
                c4_errs.join("; ")
            },
            repair_suggestions: c4_repairs,
        });
    }

    // C5: Gravity Drainage Invert Slope & Ground Cover
    let mut c5_errs: Vec<String> = Vec::new();
    let mut c5_subjects: Vec<String> = Vec::new();
    let mut c5_repairs: Vec<RepairSuggestion> = Vec::new();
    for dp in &drains {
        c5_subjects.push(dp.id.clone());
        match (manholes.get(&dp.from_pit), manholes.get(&dp.to_pit)) {
            (Some(a), Some(b)) => {
                let len_mm = seg_len(a.pos, b.pos);
                let fall_mm = a.invert_level_mm - b.invert_level_mm;
                let slope_pct = if len_mm > 1.0 { (fall_mm / len_mm) * 100.0 } else { 0.0 };
                if fall_mm <= 0.0 {
                    c5_errs.push(format!(
                        "Drain pipe '{}' ({} -> {}) has adverse/zero fall ({:.3}m -> {:.3}m)",
                        dp.id,
                        dp.from_pit,
                        dp.to_pit,
                        a.invert_level_mm / 1000.0,
                        b.invert_level_mm / 1000.0
                    ));
                } else if slope_pct + 1e-4 < dp.min_slope_pct {
                    let req_fall_mm = len_mm * (dp.min_slope_pct / 100.0);
                    let suggested_to_inv_m = (a.invert_level_mm - req_fall_mm) / 1000.0;
                    c5_errs.push(format!(
                        "Drain pipe '{}' ({} -> {}, {:.1}m) slope is {:.3}% (< min {:.2}%; fall {:.0}mm, need {:.0}mm)",
                        dp.id,
                        dp.from_pit,
                        dp.to_pit,
                        len_mm / 1000.0,
                        slope_pct,
                        dp.min_slope_pct,
                        fall_mm,
                        req_fall_mm
                    ));
                    c5_repairs.push(next_fix(format!(
                        "Lower '{}' invert_level to <= {:.3} m to achieve >= {:.2}% slope",
                        dp.to_pit, suggested_to_inv_m, dp.min_slope_pct
                    )));
                }
                let cov_a = a.ground_level_mm - a.invert_level_mm - dp.diameter_mm;
                let cov_b = b.ground_level_mm - b.invert_level_mm - dp.diameter_mm;
                if cov_a + 1e-3 < dp.min_cover_mm || cov_b + 1e-3 < dp.min_cover_mm {
                    c5_errs.push(format!(
                        "Drain pipe '{}' cover ({:.2}m at {}, {:.2}m at {}) < required {:.2}m",
                        dp.id,
                        cov_a / 1000.0,
                        dp.from_pit,
                        cov_b / 1000.0,
                        dp.to_pit,
                        dp.min_cover_mm / 1000.0
                    ));
                }
            }
            _ => {
                c5_errs.push(format!(
                    "Drain pipe '{}' references unknown manhole ('{}' or '{}')",
                    dp.id, dp.from_pit, dp.to_pit
                ));
            }
        }
    }
    if !c5_subjects.is_empty() {
        let ok = c5_errs.is_empty();
        for m in &c5_errs {
            push_err(
                "E_CIVIL_DRAIN_SLOPE",
                m.clone(),
                "Adjust downstream manhole invert_level to maintain self-cleansing slope and minimum pipe cover.",
            );
        }
        evidence.push(EvidenceRecord {
            check_id: "C5_drainage_invert_slope_and_cover".into(),
            status: if ok { VerificationStatus::ExactlyChecked } else { VerificationStatus::Violated },
            method: "exact_hydraulic_slope_and_cover".into(),
            tolerance_mm: Some(1.0),
            subjects: c5_subjects,
            details: if ok {
                "All gravity drainage runs satisfy positive fall, minimum slope, and ground cover.".into()
            } else {
                c5_errs.join("; ")
            },
            repair_suggestions: c5_repairs,
        });
    }

    // C6: Equipment / Switchgear Clearance Zones & Encroachment
    let mut c6_errs: Vec<String> = Vec::new();
    let mut c6_subjects: Vec<String> = Vec::new();
    for z in &zones {
        c6_subjects.push(z.id.clone());
        let min_dim = z.rect.width().min(z.rect.depth());
        if min_dim + 1e-3 < z.min_clear_mm {
            c6_errs.push(format!(
                "Clearance zone '{}' ({}) minimum dimension {:.0} mm < required {:.0} mm",
                z.id, z.kind, min_dim, z.min_clear_mm
            ));
        }
        for mh in manholes.values() {
            if mh.pos.x >= z.rect.min_x
                && mh.pos.x <= z.rect.max_x
                && mh.pos.y >= z.rect.min_y
                && mh.pos.y <= z.rect.max_y
            {
                c6_errs.push(format!(
                    "Manhole '{}' encroaches inside clearance zone '{}' ({})",
                    mh.id, z.id, z.kind
                ));
            }
        }
        if z.kind.contains("switchgear") || z.kind.contains("substation") {
            for r in &tracks {
                if segment_intersects_rect(r.p0, r.p1, z.rect) {
                    c6_errs.push(format!(
                        "Track '{}' encroaches inside '{}' ({})",
                        r.id, z.id, z.kind
                    ));
                }
            }
        }
    }
    if !c6_subjects.is_empty() {
        let ok = c6_errs.is_empty();
        for m in &c6_errs {
            push_err(
                "E_CIVIL_CLEARANCE_ZONE",
                m.clone(),
                "Expand clearance zone or relocate encroaching utilities/structures.",
            );
        }
        evidence.push(EvidenceRecord {
            check_id: "C6_equipment_clearance_zones".into(),
            status: if ok { VerificationStatus::ExactlyChecked } else { VerificationStatus::Violated },
            method: "exact_2d_zone_encroachment".into(),
            tolerance_mm: Some(1.0),
            subjects: c6_subjects,
            details: if ok {
                "All switchgear and equipment clearance zones meet minimum dimensions with zero encroachments.".into()
            } else {
                c6_errs.join("; ")
            },
            repair_suggestions: Vec::new(),
        });
    }

    let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);
    CanonicalIr {
        ir_version: "1.6.0".to_string(),
        project: ProjectSummaryIr {
            name: ast.name.clone(),
            domain: "civil".to_string(),
            default_unit: ast.default_unit.to_string(),
            exterior_footprint_mm: None,
            exterior_bounds: None,
            total_clear_area_m2: 0.0,
            room_count: 0,
            opening_count: 0,
            fixture_count: 0,
            component_count: entities.len(),
            net_count: drains.len() + trenches.len(),
            remaining_dof: Vec::new(),
            has_errors,
        },
        frames: vec![FrameIr {
            id: "Site".to_string(),
            kind: "Frame2".to_string(),
            dim: 2,
            handedness: "right".to_string(),
        }],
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
        views: Vec::new(),
        evidence,
        diagnostics,
    }
}
