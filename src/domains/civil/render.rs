//! 2D Site Civil & Industrial Infrastructure (`civil`) SVG preview & layered AutoCAD DXF renderer (v3.7.0).

use crate::core::ir::*;
use std::fmt::Write;

fn collect_bounds(ir: &CanonicalIr) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut push = |x: f64, y: f64| {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    };
    for e in &ir.entities {
        match &e.geometry {
            EntityGeometryIr::Rect { min, max, .. } => {
                push(min[0], min[1]);
                push(max[0], max[1]);
            }
            EntityGeometryIr::Custom { shape, data } => match shape.as_str() {
                "segment" => {
                    if let (Some(p0), Some(p1)) = (data.get("p0"), data.get("p1")) {
                        if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                            p0.get(0).and_then(|v| v.as_f64()),
                            p0.get(1).and_then(|v| v.as_f64()),
                            p1.get(0).and_then(|v| v.as_f64()),
                            p1.get(1).and_then(|v| v.as_f64()),
                        ) {
                            push(x0, y0);
                            push(x1, y1);
                        }
                    }
                }
                "polyline" => {
                    if let Some(pts) = data.get("points").and_then(|v| v.as_array()) {
                        for p in pts {
                            if let (Some(x), Some(y)) = (
                                p.get(0).and_then(|v| v.as_f64()),
                                p.get(1).and_then(|v| v.as_f64()),
                            ) {
                                push(x, y);
                            }
                        }
                    }
                }
                "circle" => {
                    if let Some(c) = data.get("center") {
                        let r = data.get("radius_mm").and_then(|v| v.as_f64()).unwrap_or(600.0);
                        if let (Some(cx), Some(cy)) = (
                            c.get(0).and_then(|v| v.as_f64()),
                            c.get(1).and_then(|v| v.as_f64()),
                        ) {
                            push(cx - r, cy - r);
                            push(cx + r, cy + r);
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    if !min_x.is_finite() {
        return (0.0, 0.0, 100_000.0, 50_000.0);
    }
    (min_x, min_y, max_x, max_y)
}

fn esc_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn render_civil_svg(ir: &CanonicalIr) -> String {
    let (min_x, min_y, max_x, max_y) = collect_bounds(ir);
    let span_x = (max_x - min_x).max(10_000.0);
    let span_y = (max_y - min_y).max(10_000.0);
    let pad_x = span_x * 0.08;
    let pad_y = span_y * 0.14;

    let canvas_w = 1400.0_f64;
    let canvas_h = 920.0_f64;
    let draw_w = canvas_w - 140.0;
    let draw_h = canvas_h - 190.0;
    let scale = (draw_w / (span_x + 2.0 * pad_x)).min(draw_h / (span_y + 2.0 * pad_y));
    let ox = 70.0 + (draw_w - (span_x + 2.0 * pad_x) * scale) * 0.5 - (min_x - pad_x) * scale;
    let oy = 80.0 + draw_h - (draw_h - (span_y + 2.0 * pad_y) * scale) * 0.5 + (min_y - pad_y) * scale;
    let map = |x: f64, y: f64| -> (f64, f64) { (ox + x * scale, oy - y * scale) };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{canvas_w:.0}\" height=\"{canvas_h:.0}\" viewBox=\"0 0 {canvas_w:.0} {canvas_h:.0}\">"
    );
    let _ = writeln!(out, "<!--EDL_VIEW ox={ox:.4} oy={oy:.4} kx={scale:.6} ky={:.6}-->", -scale);
    let _ = writeln!(
        out,
        "<rect width=\"100%\" height=\"100%\" fill=\"#f8fafc\"/>\
         <rect x=\"18\" y=\"18\" width=\"{}\" height=\"{}\" fill=\"#ffffff\" stroke=\"#1e293b\" stroke-width=\"1.5\"/>",
        canvas_w - 36.0,
        canvas_h - 36.0
    );

    let _ = writeln!(
        out,
        "<text x=\"38\" y=\"48\" font-family=\"monospace\" font-size=\"17\" font-weight=\"bold\" fill=\"#0f172a\">SITE CIVIL &amp; UTILITY INFRASTRUCTURE PLAN — {}</text>",
        esc_xml(&ir.project.name)
    );
    let passed = ir.evidence.iter().filter(|e| e.status == VerificationStatus::ExactlyChecked).count();
    let total = ir.evidence.len();
    let badge_color = if ir.project.has_errors { "#b91c1c" } else { "#15803d" };
    let badge_txt = if ir.project.has_errors {
        format!("VIOLATIONS DETECTED ({passed}/{total} CHECKS PASSED)")
    } else {
        format!("ALL CHECKS EXACTLY_CHECKED ({passed}/{total} RULES)")
    };
    let _ = writeln!(
        out,
        "<text x=\"{}\" y=\"48\" text-anchor=\"end\" font-family=\"monospace\" font-size=\"13\" font-weight=\"bold\" fill=\"{badge_color}\">{}</text>",
        canvas_w - 38.0,
        esc_xml(&badge_txt)
    );

    for e in &ir.entities {
        if e.kind != "civil.clearance_zone" {
            continue;
        }
        if let EntityGeometryIr::Rect { min, max, .. } = &e.geometry {
            let (x0, y0) = map(min[0], max[1]);
            let (x1, y1) = map(max[0], min[1]);
            let _ = writeln!(
                out,
                "<rect x=\"{x0:.1}\" y=\"{y0:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"#fef3c7\" fill-opacity=\"0.65\" stroke=\"#d97706\" stroke-width=\"1.5\" stroke-dasharray=\"6 4\"/>",
                (x1 - x0).abs(),
                (y1 - y0).abs()
            );
            let _ = writeln!(
                out,
                "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"11\" font-weight=\"bold\" fill=\"#92400e\">{}</text>",
                0.5 * (x0 + x1),
                0.5 * (y0 + y1) + 4.0,
                esc_xml(&e.id)
            );
        }
    }

    for e in &ir.entities {
        if e.kind != "civil.boundary_edge" {
            continue;
        }
        if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
            if let (Some(p0), Some(p1)) = (data.get("p0"), data.get("p1")) {
                let (x0, y0) = map(p0[0].as_f64().unwrap_or(0.0), p0[1].as_f64().unwrap_or(0.0));
                let (x1, y1) = map(p1[0].as_f64().unwrap_or(0.0), p1[1].as_f64().unwrap_or(0.0));
                let _ = writeln!(
                    out,
                    "<line x1=\"{x0:.1}\" y1=\"{y0:.1}\" x2=\"{x1:.1}\" y2=\"{y1:.1}\" stroke=\"#0284c7\" stroke-width=\"4\"/>"
                );
                let _ = writeln!(
                    out,
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"12\" font-weight=\"bold\" fill=\"#0369a1\">BOUNDARY: {}</text>",
                    0.5 * (x0 + x1),
                    0.5 * (y0 + y1) + 18.0,
                    esc_xml(&e.id)
                );
            }
        }
    }

    for e in &ir.entities {
        if e.kind != "civil.track_rail" {
            continue;
        }
        if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
            if let (Some(p0), Some(p1)) = (data.get("p0"), data.get("p1")) {
                let (x0, y0) = map(p0[0].as_f64().unwrap_or(0.0), p0[1].as_f64().unwrap_or(0.0));
                let (x1, y1) = map(p1[0].as_f64().unwrap_or(0.0), p1[1].as_f64().unwrap_or(0.0));
                let _ = writeln!(
                    out,
                    "<line x1=\"{x0:.1}\" y1=\"{y0:.1}\" x2=\"{x1:.1}\" y2=\"{y1:.1}\" stroke=\"#334155\" stroke-width=\"4\" stroke-dasharray=\"12 4\"/>"
                );
                let _ = writeln!(
                    out,
                    "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"11\" font-weight=\"bold\" fill=\"#0f172a\">TRACK: {}</text>",
                    0.5 * (x0 + x1),
                    0.5 * (y0 + y1) - 8.0,
                    esc_xml(&e.id)
                );
            }
        }
    }

    for e in &ir.entities {
        if e.kind != "civil.cable_trench" {
            continue;
        }
        if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
            if let Some(pts) = data.get("points").and_then(|v| v.as_array()) {
                let mapped: Vec<(f64, f64)> = pts
                    .iter()
                    .filter_map(|p| Some(map(p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
                    .collect();
                if mapped.len() >= 2 {
                    let pt_str: String = mapped
                        .iter()
                        .map(|(x, y)| format!("{x:.1},{y:.1}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let _ = writeln!(
                        out,
                        "<polyline points=\"{pt_str}\" fill=\"none\" stroke=\"#dc2626\" stroke-width=\"3\"/>"
                    );
                    let (mx, my) = mapped
                        .windows(2)
                        .max_by(|a, b| {
                            let la = (a[1].0 - a[0].0).hypot(a[1].1 - a[0].1);
                            let lb = (b[1].0 - b[0].0).hypot(b[1].1 - b[0].1);
                            la.partial_cmp(&lb).unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .map(|w| (0.5 * (w[0].0 + w[1].0), 0.5 * (w[0].1 + w[1].1)))
                        .unwrap_or(mapped[0]);
                    let kv = e.props.get("voltage_kv").and_then(|v| v.as_f64()).unwrap_or(11.0);
                    let fill = e.props.get("duct_fill_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let _ = writeln!(
                        out,
                        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"11\" font-weight=\"bold\" fill=\"#b91c1c\">{} ({:.1}kV, fill {:.0}%)</text>",
                        mx,
                        my - 7.0,
                        esc_xml(&e.id),
                        kv,
                        fill
                    );
                }
            }
        }
    }

    for e in &ir.entities {
        if e.kind == "civil.drain_pipe" {
            if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
                if let (Some(p0), Some(p1)) = (data.get("p0"), data.get("p1")) {
                    let (x0, y0) = map(p0[0].as_f64().unwrap_or(0.0), p0[1].as_f64().unwrap_or(0.0));
                    let (x1, y1) = map(p1[0].as_f64().unwrap_or(0.0), p1[1].as_f64().unwrap_or(0.0));
                    let _ = writeln!(
                        out,
                        "<line x1=\"{x0:.1}\" y1=\"{y0:.1}\" x2=\"{x1:.1}\" y2=\"{y1:.1}\" stroke=\"#2563eb\" stroke-width=\"2.5\" stroke-dasharray=\"8 3\"/>"
                    );
                    let sl = e.props.get("slope_pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let dia = e.props.get("diameter_mm").and_then(|v| v.as_f64()).unwrap_or(450.0);
                    let _ = writeln!(
                        out,
                        "<text x=\"{:.1}\" y=\"{:.1}\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"10.5\" fill=\"#1d4ed8\">{} DN{:.0} ({:.2}%)</text>",
                        0.5 * (x0 + x1),
                        0.5 * (y0 + y1) + 14.0,
                        esc_xml(&e.id),
                        dia,
                        sl
                    );
                }
            }
        } else if e.kind == "civil.manhole" {
            if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
                if let Some(c) = data.get("center") {
                    let (cx, cy) = map(c[0].as_f64().unwrap_or(0.0), c[1].as_f64().unwrap_or(0.0));
                    let inv = e.props.get("invert_level_m").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let _ = writeln!(
                        out,
                        "<circle cx=\"{cx:.1}\" cy=\"{cy:.1}\" r=\"7\" fill=\"#eff6ff\" stroke=\"#1d4ed8\" stroke-width=\"2\"/>"
                    );
                    let _ = writeln!(
                        out,
                        "<text x=\"{:.1}\" y=\"{:.1}\" font-family=\"monospace\" font-size=\"10\" font-weight=\"bold\" fill=\"#1e3a8a\">{} IL={:.2}m</text>",
                        cx + 10.0,
                        cy - 6.0,
                        esc_xml(&e.id),
                        inv
                    );
                }
            }
        }
    }

    let fy = canvas_h - 42.0;
    let _ = writeln!(
        out,
        "<line x1=\"38\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"#cbd5e1\" stroke-width=\"1\"/>",
        fy - 18.0,
        canvas_w - 38.0,
        fy - 18.0
    );
    let _ = writeln!(
        out,
        "<text x=\"38\" y=\"{fy:.0}\" font-family=\"monospace\" font-size=\"11\" fill=\"#334155\">LEGEND: [Blue Solid] Site Boundary | [Slate Dashed] Track Rails | [Red Solid] MV/LV Cable Trench | [Blue Dashed] Drainage Pipe + Manholes | [Amber] Clearance Zone</text>"
    );
    let _ = writeln!(out, "</svg>");
    out
}

pub fn export_civil_dxf(ir: &CanonicalIr) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "0\nSECTION\n2\nHEADER");
    let _ = writeln!(out, "9\n$ACADVER\n1\nAC1009");
    let _ = writeln!(out, "9\n$INSUNITS\n70\n4");
    let _ = writeln!(out, "0\nENDSEC");

    let _ = writeln!(out, "0\nSECTION\n2\nTABLES");
    let _ = writeln!(out, "0\nTABLE\n2\nLAYER\n70\n7");
    for (name, color) in [
        ("C-BOUNDARY", 4),
        ("C-TRACK", 7),
        ("C-TRENCH", 1),
        ("C-DRAIN", 5),
        ("C-MANHOLE", 5),
        ("C-CLEARANCE", 2),
        ("C-TEXT", 7),
    ] {
        let _ = writeln!(out, "0\nLAYER\n2\n{name}\n70\n0\n62\n{color}\n6\nCONTINUOUS");
    }
    let _ = writeln!(out, "0\nENDTAB\n0\nENDSEC");
    let _ = writeln!(out, "0\nSECTION\n2\nENTITIES");

    for e in &ir.entities {
        match (&e.kind[..], &e.geometry) {
            ("civil.boundary_edge" | "civil.track_rail" | "civil.drain_pipe", EntityGeometryIr::Custom { data, .. }) => {
                let layer = match e.kind.as_str() {
                    "civil.boundary_edge" => "C-BOUNDARY",
                    "civil.track_rail" => "C-TRACK",
                    _ => "C-DRAIN",
                };
                if let (Some(p0), Some(p1)) = (data.get("p0"), data.get("p1")) {
                    let (x0, y0) = (p0[0].as_f64().unwrap_or(0.0), p0[1].as_f64().unwrap_or(0.0));
                    let (x1, y1) = (p1[0].as_f64().unwrap_or(0.0), p1[1].as_f64().unwrap_or(0.0));
                    let _ = writeln!(
                        out,
                        "0\nLINE\n8\n{layer}\n10\n{x0:.3}\n20\n{y0:.3}\n30\n0.0\n11\n{x1:.3}\n21\n{y1:.3}\n31\n0.0"
                    );
                    let _ = writeln!(
                        out,
                        "0\nTEXT\n8\nC-TEXT\n10\n{:.3}\n20\n{:.3}\n30\n0.0\n40\n400.0\n1\n{}",
                        0.5 * (x0 + x1),
                        0.5 * (y0 + y1) + 250.0,
                        e.id
                    );
                }
            }
            ("civil.cable_trench", EntityGeometryIr::Custom { data, .. }) => {
                if let Some(pts) = data.get("points").and_then(|v| v.as_array()) {
                    for w in pts.windows(2) {
                        let (x0, y0) = (w[0][0].as_f64().unwrap_or(0.0), w[0][1].as_f64().unwrap_or(0.0));
                        let (x1, y1) = (w[1][0].as_f64().unwrap_or(0.0), w[1][1].as_f64().unwrap_or(0.0));
                        let _ = writeln!(
                            out,
                            "0\nLINE\n8\nC-TRENCH\n10\n{x0:.3}\n20\n{y0:.3}\n30\n0.0\n11\n{x1:.3}\n21\n{y1:.3}\n31\n0.0"
                        );
                    }
                }
            }
            ("civil.manhole", EntityGeometryIr::Custom { data, .. }) => {
                if let Some(c) = data.get("center") {
                    let cx = c[0].as_f64().unwrap_or(0.0);
                    let cy = c[1].as_f64().unwrap_or(0.0);
                    let r = data.get("radius_mm").and_then(|v| v.as_f64()).unwrap_or(600.0);
                    let _ = writeln!(
                        out,
                        "0\nCIRCLE\n8\nC-MANHOLE\n10\n{cx:.3}\n20\n{cy:.3}\n30\n0.0\n40\n{r:.3}"
                    );
                    let _ = writeln!(
                        out,
                        "0\nTEXT\n8\nC-TEXT\n10\n{:.3}\n20\n{:.3}\n30\n0.0\n40\n350.0\n1\n{}",
                        cx + r + 150.0,
                        cy,
                        e.id
                    );
                }
            }
            ("civil.clearance_zone", EntityGeometryIr::Rect { min, max, .. }) => {
                let pts = [
                    (min[0], min[1]),
                    (max[0], min[1]),
                    (max[0], max[1]),
                    (min[0], max[1]),
                ];
                for i in 0..4 {
                    let (x0, y0) = pts[i];
                    let (x1, y1) = pts[(i + 1) % 4];
                    let _ = writeln!(
                        out,
                        "0\nLINE\n8\nC-CLEARANCE\n10\n{x0:.3}\n20\n{y0:.3}\n30\n0.0\n11\n{x1:.3}\n21\n{y1:.3}\n31\n0.0"
                    );
                }
            }
            _ => {}
        }
    }
    let _ = writeln!(out, "0\nENDSEC\n0\nEOF");
    out
}
