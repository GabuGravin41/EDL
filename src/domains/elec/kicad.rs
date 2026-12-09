use crate::core::geom::Side;
use crate::core::ir::*;
use crate::domains::elec::ast::PinRole;
use crate::domains::elec::symbols::{build_symbol_graphic, SymPrim};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// Export a valid KiCad 8/9 S-expression schematic (`.kicad_sch`) directly from Canonical IR.
/// - All coordinates snapped to KiCad's 2.54mm (100 mil) grid
/// - Embeds clean per-component `lib_symbols` with exact pin names, numbers, electrical types, and coordinates
/// - Emits orthogonal `wire` segments, `junction` dots, and net `label`s
/// - Verified against `kicad-cli sch erc` and `kicad-cli sch export svg`
pub fn export_kicad_sch(ir: &CanonicalIr) -> String {
    let first_sheet = if ir.views.len() > 1 {
        ir.views.first().map(|v| v.id.as_str())
    } else {
        None
    };
    export_kicad_sheet(ir, first_sheet, None, 1)
}

/// Export a complete KiCad 9 schematic project (1 file for single-sheet, or root hierarchical sheet +
/// per-sheet `.kicad_sch` sub-sheets for multi-sheet projects, plus `edl_power.kicad_sym`,
/// `sym-lib-table`, and `<project>.kicad_pro` when custom/isolated power rails are used).
/// Key = filename, Value = file contents.
pub fn export_kicad_project(ir: &CanonicalIr) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let proj_slug = sanitize_filename(&ir.project.name);
    let root_file = format!("{proj_slug}.kicad_sch");
    if !ir.explicit_sheets.is_empty() {
        // Build recursive KiCad hierarchy map: sheet_file -> Vec<(semantic_path, uuid_path)>
        // so single-use AND reused multi-level child sheets emit exact `(path "/root_uuid/sheet_uuid/...")`!
        let mut by_file: BTreeMap<String, &ExplicitSchematicSheetIr> = BTreeMap::new();
        for (idx, es) in ir.explicit_sheets.iter().enumerate() {
            let fname = es.sheet_file.clone().unwrap_or_else(|| {
                if idx == 0 {
                    root_file.clone()
                } else {
                    format!("{}.kicad_sch", sanitize_filename(&es.sheet_id))
                }
            });
            by_file.insert(fname, es);
        }

        let root_es = &ir.explicit_sheets[0];
        let root_fname = root_es
            .sheet_file
            .clone()
            .unwrap_or_else(|| root_file.clone());
        let root_uuid = det_uuid("root", &root_es.sheet_id);

        let mut sheet_inst_paths: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        fn walk_hierarchy(
            cur_file: &str,
            sem_prefix: &str,
            uuid_prefix: &str,
            by_file: &BTreeMap<String, &ExplicitSchematicSheetIr>,
            out_map: &mut BTreeMap<String, Vec<(String, String)>>,
            depth: usize,
        ) {
            if depth > 12 {
                return;
            }
            out_map
                .entry(cur_file.to_string())
                .or_default()
                .push((sem_prefix.to_string(), uuid_prefix.to_string()));
            let Some(es) = by_file.get(cur_file) else {
                return;
            };
            let cur_dir = std::path::Path::new(cur_file)
                .parent()
                .filter(|p| !p.as_os_str().is_empty());
            for (bi, sb) in es.sheet_blocks.iter().enumerate() {
                let su = det_uuid("exp_sheet", &format!("{}_{bi}_{}", es.sheet_id, sb.name));
                let child_file = if by_file.contains_key(&sb.file) {
                    sb.file.clone()
                } else if let Some(dir) = cur_dir {
                    dir.join(&sb.file).to_string_lossy().replace('\\', "/")
                } else {
                    sb.file.clone()
                };
                let next_sem = if sem_prefix == "/" {
                    format!("/{}", sb.name)
                } else {
                    format!("{sem_prefix}/{}", sb.name)
                };
                let next_uuid = format!("{uuid_prefix}/{su}");
                walk_hierarchy(&child_file, &next_sem, &next_uuid, by_file, out_map, depth + 1);
            }
        }
        walk_hierarchy(
            &root_fname,
            "/",
            &format!("/{root_uuid}"),
            &by_file,
            &mut sheet_inst_paths,
            0,
        );

        for (idx, es) in ir.explicit_sheets.iter().enumerate() {
            let fname = es.sheet_file.clone().unwrap_or_else(|| {
                if idx == 0 {
                    root_file.clone()
                } else {
                    format!("{}.kicad_sch", sanitize_filename(&es.sheet_id))
                }
            });
            let paths = sheet_inst_paths.get(&fname).cloned().unwrap_or_else(|| {
                let u = det_uuid("root", &es.sheet_id);
                vec![("/".to_string(), format!("/{u}"))]
            });
            files.insert(fname, export_explicit_kicad_sheet(ir, es, &paths, idx + 1));
        }
        return files;
    }

    let mut custom_power_syms: BTreeMap<String, (String, bool)> = BTreeMap::new();
    let empty_hier: BTreeSet<String> = BTreeSet::new();
    let project_extra_libs = collect_extra_symbol_libs(ir);
    if ir.views.len() <= 1 {
        let sch = export_kicad_sheet_inner(
            ir,
            None,
            None,
            1,
            &empty_hier,
            Some(&mut custom_power_syms),
        );
        files.insert(root_file, sch);
        attach_custom_power_project_files(&proj_slug, &custom_power_syms, &project_extra_libs, &mut files);
        return files;
    }

    // Collect cross-sheet non-power/non-ground signal nets that have `global_flag` terminals on >= 2 sheets.
    // These become true KiCad 9 hierarchical sheet pins wired cleanly on the root sheet!
    let mut net_to_sheets: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let view_idx_by_id: BTreeMap<&str, usize> = ir
        .views
        .iter()
        .enumerate()
        .map(|(i, v)| (v.id.as_str(), i))
        .collect();
    let mut global_power_rails: BTreeSet<String> = BTreeSet::new();
    let mut global_gnd_rails: BTreeSet<String> = BTreeSet::new();
    for route in &ir.schematic_routes {
        if route.is_ground {
            global_gnd_rails.insert(route.net_id.clone());
        } else if route.is_power {
            global_power_rails.insert(route.net_id.clone());
        }
        if route.is_power || route.is_ground {
            continue;
        }
        let has_flag = route.terminals.iter().any(|t| t.kind == "global_flag");
        if !has_flag {
            continue;
        }
        if let Some(s_id) = route.sheet.as_deref() {
            if let Some(&v_idx) = view_idx_by_id.get(s_id) {
                net_to_sheets.entry(route.net_id.clone()).or_default().insert(v_idx);
            }
        }
    }
    let hier_signal_nets: BTreeSet<String> = net_to_sheets
        .iter()
        .filter(|(_, sheets)| sheets.len() >= 2)
        .map(|(net, _)| net.clone())
        .collect();

    // Partition hierarchical nets into:
    //  - Horizontal top-row peer nets (ONLY connecting Sheet 0 and Sheet 1 in a 2x2 layout)
    //  - Horizontal bottom-row peer nets (ONLY connecting Sheet 2 and Sheet 3 in a 2x2 layout)
    //  - Central horizontal bus nets (all other multi-sheet nets: top<->bottom or 3+ sheets)
    let is_2x2 = ir.views.len() <= 4;
    let cols_per_row = if is_2x2 { 2 } else { 3 };
    let mut top_horiz_nets: Vec<String> = Vec::new();
    let mut bot_horiz_nets: Vec<String> = Vec::new();
    let mut bus_nets: Vec<String> = Vec::new();
    for net in &hier_signal_nets {
        let sheets = &net_to_sheets[net];
        if is_2x2 && sheets.len() == 2 && sheets.contains(&0) && sheets.contains(&1) {
            top_horiz_nets.push(net.clone());
        } else if is_2x2 && sheets.len() == 2 && sheets.contains(&2) && sheets.contains(&3) {
            bot_horiz_nets.push(net.clone());
        } else {
            bus_nets.push(net.clone());
        }
    }

    // Choose generous A3 or A2 landscape canvas for clean hierarchical root wiring
    let use_a2 = !is_2x2 || bus_nets.len() > 8;
    let (paper_str, sheet_w, sheet_h) = if use_a2 {
        ("A2", 594.0_f64, 420.0_f64)
    } else {
        ("A3", 420.0_f64, 297.0_f64)
    };
    let snap254 = |v: f64| -> f64 { (v / 2.54).round() * 2.54 };

    // Compute clean 2x2 (or 3xN) sheet boxes with generous central horizontal bus corridor
    // and >= 56mm bottom clearance so bottom-row sheets NEVER touch the title block or legend box!
    let margin_x = if use_a2 { 35.56 } else { 25.40 };
    let top_y = if use_a2 { 45.72 } else { 35.56 };
    let bus_corridor_h = snap254(((bus_nets.len().max(4) as f64) * 5.08 + 25.40).max(45.72));
    let box_w = if is_2x2 {
        snap254(if use_a2 { 218.44 } else { 152.40 })
    } else {
        snap254(152.40)
    };
    let gap_x = if is_2x2 {
        snap254(sheet_w - 2.0 * margin_x - 2.0 * box_w).max(50.80)
    } else {
        snap254(35.56)
    };
    let rows_total = (ir.views.len() + cols_per_row - 1) / cols_per_row;
    let bottom_reserve = if use_a2 { 60.96 } else { 55.88 };
    let box_h = if rows_total <= 2 {
        snap254(((sheet_h - top_y - bottom_reserve - bus_corridor_h) / 2.0).clamp(55.88, 101.60))
    } else {
        snap254(60.96)
    };

    let sheet_rect = |idx: usize| -> (f64, f64, f64, f64) {
        let col = idx % cols_per_row;
        let row = idx / cols_per_row;
        let sx = snap254(margin_x + (col as f64) * (box_w + gap_x));
        let sy = if row == 0 {
            top_y
        } else {
            snap254(top_y + box_h + bus_corridor_h + ((row - 1) as f64) * (box_h + 30.48))
        };
        (sx, sy, box_w, box_h)
    };

    // Assign exact pin coordinates `(net, x, y, angle)` on each sheet box
    // KiCad 9 sheet pin angles: right = 0, left = 180, top = 90, bottom = 270.
    let mut sheet_pins: Vec<Vec<(String, f64, f64, i32)>> = vec![Vec::new(); ir.views.len()];
    // Track per-net pin points to wire on the root sheet
    let mut root_wire_segs: Vec<((f64, f64), (f64, f64))> = Vec::new();
    let mut root_pin_pts: Vec<(f64, f64)> = Vec::new();
    let mut root_junctions: Vec<(f64, f64)> = Vec::new();

    // 1. Direct horizontal top-row connections (Sheet 0 right -> Sheet 1 left)
    if !top_horiz_nets.is_empty() {
        let (s0x, s0y, s0w, s0h) = sheet_rect(0);
        let (s1x, _, _, _) = sheet_rect(1);
        let pitch = snap254(((s0h - 20.32) / (top_horiz_nets.len() as f64 + 1.0)).clamp(5.08, 12.70));
        let start_y = snap254(s0y + 15.24);
        for (i, net) in top_horiz_nets.iter().enumerate() {
            let py = snap254(start_y + (i as f64) * pitch);
            let p0 = (s0x + s0w, py);
            let p1 = (s1x, py);
            sheet_pins[0].push((net.clone(), p0.0, p0.1, 0));
            sheet_pins[1].push((net.clone(), p1.0, p1.1, 180));
            root_pin_pts.push(p0);
            root_pin_pts.push(p1);
            root_wire_segs.push((p0, p1));
        }
    }

    // 2. Direct horizontal bottom-row connections (Sheet 2 right -> Sheet 3 left)
    if !bot_horiz_nets.is_empty() && ir.views.len() >= 4 {
        let (s2x, s2y, s2w, s2h) = sheet_rect(2);
        let (s3x, _, _, _) = sheet_rect(3);
        let pitch = snap254(((s2h - 20.32) / (bot_horiz_nets.len() as f64 + 1.0)).clamp(5.08, 12.70));
        let start_y = snap254(s2y + 15.24);
        for (i, net) in bot_horiz_nets.iter().enumerate() {
            let py = snap254(start_y + (i as f64) * pitch);
            let p0 = (s2x + s2w, py);
            let p1 = (s3x, py);
            sheet_pins[2].push((net.clone(), p0.0, p0.1, 0));
            sheet_pins[3].push((net.clone(), p1.0, p1.1, 180));
            root_pin_pts.push(p0);
            root_pin_pts.push(p1);
            root_wire_segs.push((p0, p1));
        }
    }

    // 3. Central horizontal bus connections (top-row bottom edge `270` <-> bottom-row top edge `90`)
    // Allocate clean X slots per sheet edge using EVEN/ODD 2.54mm grid parity between top-row
    // and bottom-row sheets so no top-row vertical drop can EVER collide with a bottom-row drop!
    let mut edge_slots: BTreeMap<(usize, String), (f64, f64, i32)> = BTreeMap::new();
    let mut max_edge_pins = 0usize;
    for s_idx in 0..ir.views.len() {
        let c = bus_nets.iter().filter(|n| net_to_sheets[*n].contains(&s_idx)).count();
        max_edge_pins = max_edge_pins.max(c);
    }
    let _ = max_edge_pins;
    for s_idx in 0..ir.views.len() {
        let nets_here: Vec<&String> = bus_nets
            .iter()
            .filter(|n| net_to_sheets[*n].contains(&s_idx))
            .collect();
        if nets_here.is_empty() {
            continue;
        }
        let (sx, sy, sw, sh) = sheet_rect(s_idx);
        let row = s_idx / cols_per_row;
        let (py, angle) = if row == 0 {
            (sy + sh, 270) // Bottom edge of top-row sheet
        } else {
            (sy, 90) // Top edge of bottom-row sheet
        };
        let usable_w = (sw - 15.24).max(25.40);
        // Always use an EVEN multiple of 2.54mm (5.08, 10.16, ...) for pitch, and offset
        // bottom-row sheets by +2.54mm so top drops lie on EVEN grid columns and bottom drops
        // lie strictly on ODD grid columns (0 vertical overlaps guaranteed!).
        let raw_step_254 = (usable_w / (nets_here.len() as f64 + 1.0) / 2.54).floor() as i32;
        let step_254 = ((raw_step_254 / 2) * 2).clamp(2, 4);
        let pitch = (step_254 as f64) * 2.54;
        let base_col_254 = ((sx + 10.16) / 2.54).round() as i32;
        let even_base = if base_col_254 % 2 == 0 { base_col_254 } else { base_col_254 + 1 };
        let parity_offset = if row == 0 { 0 } else { 1 };
        let start_x = ((even_base + parity_offset) as f64) * 2.54;
        for (k, net) in nets_here.iter().enumerate() {
            let px = start_x + (k as f64) * pitch;
            sheet_pins[s_idx].push(((*net).clone(), px, py, angle));
            edge_slots.insert((s_idx, (*net).clone()), (px, py, angle));
            root_pin_pts.push((px, py));
        }
    }
    let bus_y_start = snap254(top_y + box_h + 10.16);
    for (n_idx, net) in bus_nets.iter().enumerate() {
        let mut pts: Vec<(f64, f64)> = net_to_sheets[net]
            .iter()
            .filter_map(|&si| edge_slots.get(&(si, net.clone())).map(|&(x, y, _)| (x, y)))
            .collect();
        if pts.len() < 2 {
            continue;
        }
        pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        let track_y = snap254(bus_y_start + (n_idx as f64) * 5.08);
        let min_x = pts.first().unwrap().0;
        let max_x = pts.last().unwrap().0;
        if (max_x - min_x).abs() > 0.01 {
            root_wire_segs.push(((min_x, track_y), (max_x, track_y)));
        }
        for &(px, py) in &pts {
            if (py - track_y).abs() > 0.01 {
                root_wire_segs.push(((px, py), (px, track_y)));
            }
            // Emit junction dot on interior horizontal bus taps
            if (px - min_x).abs() > 0.01 && (px - max_x).abs() > 0.01 {
                root_junctions.push((px, track_y));
            }
        }
    }

    // Split all root wires at every interior pin and junction coordinate (mandatory for KiCad 9 connectivity!)
    let mut split_pts: Vec<(f64, f64)> = root_pin_pts.clone();
    split_pts.extend(root_junctions.iter().copied());
    for &(a, b) in &root_wire_segs {
        split_pts.push(a);
        split_pts.push(b);
    }
    let final_root_wires = split_orthogonal_wires(&root_wire_segs, &split_pts);

    // Emit Root Sheet `.kicad_sch`
    let root_uuid = det_uuid("root", &ir.project.name);
    let mut root = String::new();
    let _ = writeln!(root, "(kicad_sch");
    let _ = writeln!(root, "  (version 20231120)");
    let _ = writeln!(root, "  (generator \"edl\")");
    let _ = writeln!(root, "  (generator_version \"3.6.0\")");
    let _ = writeln!(root, "  (uuid \"{root_uuid}\")");
    let _ = writeln!(root, "  (paper \"{paper_str}\")");
    let _ = writeln!(root, "  (title_block");
    let _ = writeln!(root, "    (title \"{} - Root Hierarchy\")", escape_sexpr(&ir.project.name));
    let _ = writeln!(
        root,
        "    (comment 1 \"Generated by EDL v3.6.0 ({} sheets, {} inter-sheet signals)\")",
        ir.views.len(),
        hier_signal_nets.len()
    );
    let _ = writeln!(root, "  )");
    let _ = writeln!(root, "  (lib_symbols)");

    // Top System Hierarchy Banner
    let banner_u = det_uuid("root_banner", &ir.project.name);
    let _ = writeln!(
        root,
        "  (text \"{} — SYSTEM HIERARCHY\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 3.048 3.048) (bold yes) (color 30 58 138 1))) (uuid \"{banner_u}\"))",
        escape_sexpr(&ir.project.name.replace('_', " ").to_ascii_uppercase()),
        snap254(sheet_w * 0.5),
        snap254(top_y - 15.24)
    );

    // Optional Power & Galvanic Isolation Domain Legend Box (cleanly below Sheet 3, clear of title block!)
    if !global_power_rails.is_empty() || !global_gnd_rails.is_empty() {
        let pwr_list: Vec<&str> = global_power_rails.iter().map(|s| s.as_str()).take(10).collect();
        let gnd_list: Vec<&str> = global_gnd_rails.iter().map(|s| s.as_str()).take(6).collect();
        let legend_x = margin_x;
        let legend_y = snap254(sheet_h - 43.18);
        let legend_w = snap254(if use_a2 { 279.40 } else { 203.20 });
        let legend_h = 25.40_f64;
        let lru = det_uuid("root_legend_rect", &ir.project.name);
        let ltu = det_uuid("root_legend_txt", &ir.project.name);
        let _ = writeln!(
            root,
            "  (rectangle (start {:.2} {:.2}) (end {:.2} {:.2}) (stroke (width 0.25) (type solid) (color 153 27 27 0.85)) (fill (type color) (color 254 242 242 0.7)) (uuid \"{lru}\"))",
            legend_x, legend_y, legend_x + legend_w, legend_y + legend_h
        );
        let legend_body = format!(
            "GLOBAL POWER & ISOLATION DOMAINS\nPower Rails: {}\nGround Domains ({}): {}",
            if pwr_list.is_empty() { "None".to_string() } else { pwr_list.join(", ") },
            gnd_list.len(),
            if gnd_list.is_empty() { "None".to_string() } else { gnd_list.join("  |  ") },
        );
        let _ = writeln!(
            root,
            "  (text \"{}\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 1.524 1.524) (color 127 29 29 1)) (justify left top)) (uuid \"{ltu}\"))",
            escape_sexpr(&legend_body),
            legend_x + 5.08,
            legend_y + 3.81
        );
    }

    // Emit root inter-sheet wires and junctions
    for (wi, &(p0, p1)) in final_root_wires.iter().enumerate() {
        let wu = det_uuid("root_wire", &format!("{wi}_{:.2}_{:.2}_{:.2}_{:.2}", p0.0, p0.1, p1.0, p1.1));
        let _ = writeln!(
            root,
            "  (wire (pts (xy {:.2} {:.2}) (xy {:.2} {:.2})) (stroke (width 0) (type default)) (uuid \"{wu}\"))",
            p0.0, p0.1, p1.0, p1.1
        );
    }
    let mut seen_j: BTreeSet<(i64, i64)> = BTreeSet::new();
    for (ji, &(jx, jy)) in root_junctions.iter().enumerate() {
        let key = ((jx * 100.0).round() as i64, (jy * 100.0).round() as i64);
        if !seen_j.insert(key) {
            continue;
        }
        let ju = det_uuid("root_junc", &format!("{ji}_{jx:.2}_{jy:.2}"));
        let _ = writeln!(
            root,
            "  (junction (at {:.2} {:.2}) (diameter 0) (color 0 0 0 0) (uuid \"{ju}\"))",
            jx, jy
        );
    }

    // Emit sheet blocks (with explicit hierarchical pins!) and child `.kicad_sch` files
    let mut sheet_instance_entries: Vec<(String, usize)> = Vec::new();
    for (idx, view) in ir.views.iter().enumerate() {
        let sheet_uuid = det_uuid("sheet_box", &view.id);
        let fname = format!("{}.kicad_sch", sanitize_filename(&view.id));
        let (sx, sy, bw, bh) = sheet_rect(idx);
        let n_comps = ir
            .entities
            .iter()
            .filter(|e| e.props.get("sheet").and_then(|v| v.as_str()) == Some(view.id.as_str()))
            .count();
        let n_nets = ir
            .schematic_routes
            .iter()
            .filter(|r| r.sheet.as_deref() == Some(view.id.as_str()))
            .count();
        let _ = writeln!(root, "  (sheet");
        let _ = writeln!(root, "    (at {sx:.2} {sy:.2})");
        let _ = writeln!(root, "    (size {bw:.2} {bh:.2})");
        let _ = writeln!(root, "    (fields_autoplaced yes)");
        let _ = writeln!(root, "    (stroke (width 0.30) (type solid) (color 37 99 235 1))");
        let _ = writeln!(root, "    (fill (color 239 246 255 0.65))");
        let _ = writeln!(root, "    (uuid \"{sheet_uuid}\")");
        // Place Sheetname & Sheetfile on edges FREE of hierarchical pins so labels never overlap wires!
        let row = idx / cols_per_row;
        let (name_x, name_y, name_just, file_x, file_y, file_just) = if row == 0 {
            // Top-row sheets have pins on bottom edge -> put BOTH Sheetname (left) & Sheetfile (right) cleanly ABOVE top edge!
            (sx, sy - 1.52, "left bottom", sx + bw, sy - 1.52, "right bottom")
        } else {
            // Bottom-row sheets have pins on top edge -> put BOTH Sheetname (left) & Sheetfile (right) cleanly BELOW bottom edge!
            (sx, sy + bh + 1.52, "left top", sx + bw, sy + bh + 1.52, "right top")
        };
        let _ = writeln!(
            root,
            "    (property \"Sheetname\" \"{}\" (at {name_x:.2} {name_y:.2} 0) (effects (font (size 2.032 2.032) (bold yes) (color 29 78 216 1)) (justify {name_just})))",
            escape_sexpr(&view.id),
        );
        let _ = writeln!(
            root,
            "    (property \"Sheetfile\" \"{}\" (at {file_x:.2} {file_y:.2} 0) (effects (font (size 1.27 1.27) (color 71 85 105 1)) (justify {file_just})))",
            escape_sexpr(&fname),
        );
        for (p_idx, (pname, px, py, pang)) in sheet_pins[idx].iter().enumerate() {
            let spu = det_uuid("root_spin", &format!("{}_{p_idx}_{pname}", view.id));
            let just = match pang {
                0 => "right",
                180 => "left",
                90 => "left",
                270 => "right",
                _ => "left",
            };
            let _ = writeln!(
                root,
                "    (pin \"{}\" bidirectional (at {px:.2} {py:.2} {pang}) (effects (font (size 1.27 1.27)) (justify {just})) (uuid \"{spu}\"))",
                escape_sexpr(pname)
            );
        }
        let _ = writeln!(root, "    (instances");
        let _ = writeln!(root, "      (project \"{}\"", escape_sexpr(&ir.project.name));
        let _ = writeln!(root, "        (path \"/{root_uuid}\" (page \"{}\"))", idx + 2);
        let _ = writeln!(root, "      )");
        let _ = writeln!(root, "    )");
        let _ = writeln!(root, "  )");

        // Rich inside-box summary card (sheet title, component/net count, paper size, zone names)
        let info_title = view.title.as_deref().unwrap_or(&view.id);
        let zone_names: Vec<&str> = ir
            .schematic_groups
            .iter()
            .filter(|g| g.sheet.as_deref() == Some(view.id.as_str()))
            .map(|g| g.name.as_str())
            .take(5)
            .collect();
        let summary_text = if zone_names.is_empty() {
            format!("{info_title}\n{n_comps} components | {n_nets} nets | {}", view.sheet)
        } else {
            format!(
                "{info_title}\n{n_comps} components | {n_nets} nets | {}\nZones: {}",
                view.sheet,
                zone_names.join(", ")
            )
        };
        let itu = det_uuid("root_sheet_info", &view.id);
        let text_y = if row == 0 {
            sy + 6.35
        } else {
            sy + 22.86
        };
        let _ = writeln!(
            root,
            "  (text \"{}\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 1.524 1.524) (color 30 41 59 1)) (justify left top)) (uuid \"{itu}\"))",
            escape_sexpr(&summary_text),
            sx + 5.08,
            text_y
        );

        let hier_path = format!("/{root_uuid}/{sheet_uuid}");
        sheet_instance_entries.push((format!("/{sheet_uuid}"), idx + 2));
        files.insert(
            fname,
            export_kicad_sheet_inner(
                ir,
                Some(&view.id),
                Some(&hier_path),
                idx + 2,
                &hier_signal_nets,
                Some(&mut custom_power_syms),
            ),
        );
    }

    let _ = writeln!(root, "  (sheet_instances");
    let _ = writeln!(root, "    (path \"/\" (page \"1\"))");
    for (spath, pnum) in &sheet_instance_entries {
        let _ = writeln!(root, "    (path \"{spath}\" (page \"{pnum}\"))");
    }
    let _ = writeln!(root, "  )");
    let _ = writeln!(root, ")");
    files.insert(root_file, root);
    attach_custom_power_project_files(&proj_slug, &custom_power_syms, &project_extra_libs, &mut files);
    files
}

fn collect_extra_symbol_libs(ir: &CanonicalIr) -> Vec<std::path::PathBuf> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for ent in &ir.entities {
        if let Some(arr) = ent.props.get("symbol_libs").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    if seen.insert(s.to_string()) {
                        out.push(std::path::PathBuf::from(s));
                    }
                }
            }
        }
    }
    out
}

fn attach_custom_power_project_files(
    proj_slug: &str,
    custom_power_syms: &BTreeMap<String, (String, bool)>,
    extra_libs: &[std::path::PathBuf],
    files: &mut BTreeMap<String, String>,
) {
    if custom_power_syms.is_empty() && extra_libs.is_empty() {
        return;
    }
    // Emit minimal KiCad 9 `.kicad_pro` so `${KIPRJMOD}` resolves cleanly in kicad-cli & KiCad GUI
    let pro_name = format!("{proj_slug}.kicad_pro");
    let pro_content = format!(
        "{{\n  \"meta\": {{\n    \"filename\": \"{pro_name}\",\n    \"version\": 1\n  }},\n  \"schematic\": {{\n    \"drawing\": {{\n      \"default_line_thickness\": 6.0\n    }}\n  }}\n}}\n"
    );
    files.insert(pro_name, pro_content);

    let mut sym_table = String::from("(sym_lib_table\n  (version 7)\n");
    if !custom_power_syms.is_empty() {
        let mut lib = String::new();
        let _ = writeln!(lib, "(kicad_symbol_lib");
        let _ = writeln!(lib, "  (version 20231120)");
        let _ = writeln!(lib, "  (generator \"edl\")");
        let _ = writeln!(lib, "  (generator_version \"3.6.0\")");
        for (sym_id, (net_label, is_gnd)) in custom_power_syms {
            lib.push_str(&format_custom_power_symbol(None, sym_id, net_label, *is_gnd, "  "));
        }
        let _ = writeln!(lib, ")");
        files.insert("edl_power.kicad_sym".to_string(), lib);
        let _ = writeln!(
            sym_table,
            "  (lib (name \"edl_power\")(type \"KiCad\")(uri \"${{KIPRJMOD}}/edl_power.kicad_sym\")(options \"\")(descr \"EDL custom and isolated power symbols\"))"
        );
    }
    let mut reg_names: BTreeSet<String> = BTreeSet::new();
    for p in extra_libs {
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            if reg_names.insert(stem.to_string()) {
                let uri = p.to_string_lossy().replace('\\', "/");
                let _ = writeln!(
                    sym_table,
                    "  (lib (name \"{}\")(type \"KiCad\")(uri \"{}\")(options \"\")(descr \"EDL project symbol library\"))",
                    escape_sexpr(stem),
                    escape_sexpr(&uri)
                );
            }
        }
    }
    sym_table.push_str(")\n");
    files.insert("sym-lib-table".to_string(), sym_table);
}

fn format_custom_power_symbol(
    lib_prefix: Option<&str>,
    sym_id_raw: &str,
    net_label: &str,
    is_gnd: bool,
    indent: &str,
) -> String {
    let esc = escape_sexpr(net_label);
    let sym_id = escape_sexpr(sym_id_raw);
    let full_name = match lib_prefix {
        Some(lp) => format!("{lp}:{sym_id}"),
        None => sym_id.clone(),
    };
    let mut s = String::new();
    let _ = writeln!(s, "{indent}(symbol \"{full_name}\"");
    let _ = writeln!(s, "{indent}  (power)");
    let _ = writeln!(s, "{indent}  (pin_numbers hide)");
    let _ = writeln!(s, "{indent}  (pin_names (offset 0) hide)");
    let _ = writeln!(s, "{indent}  (exclude_from_sim no)");
    let _ = writeln!(s, "{indent}  (in_bom no)");
    let _ = writeln!(s, "{indent}  (on_board no)");
    if is_gnd {
        let _ = writeln!(
            s,
            "{indent}  (property \"Reference\" \"#PWR\" (at 0 -6.35 0) (effects (font (size 1.27 1.27)) (hide yes)))"
        );
        let _ = writeln!(
            s,
            "{indent}  (property \"Value\" \"{esc}\" (at 0 -3.81 0) (effects (font (size 1.27 1.27))))"
        );
    } else {
        let _ = writeln!(
            s,
            "{indent}  (property \"Reference\" \"#PWR\" (at 0 -3.81 0) (effects (font (size 1.27 1.27)) (hide yes)))"
        );
        let _ = writeln!(
            s,
            "{indent}  (property \"Value\" \"{esc}\" (at 0 3.556 0) (effects (font (size 1.27 1.27))))"
        );
    }
    let _ = writeln!(
        s,
        "{indent}  (property \"Footprint\" \"\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"
    );
    let _ = writeln!(
        s,
        "{indent}  (property \"Datasheet\" \"\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"
    );
    let _ = writeln!(s, "{indent}  (symbol \"{sym_id}_0_1\"");
    if is_gnd {
        let _ = writeln!(
            s,
            "{indent}    (polyline (pts (xy 0 0) (xy 0 -1.27) (xy 1.27 -1.27) (xy 0 -2.54) (xy -1.27 -1.27) (xy 0 -1.27)) (stroke (width 0) (type default)) (fill (type none)))"
        );
    } else {
        let _ = writeln!(
            s,
            "{indent}    (polyline (pts (xy -0.762 1.27) (xy 0 2.54)) (stroke (width 0) (type default)) (fill (type none)))"
        );
        let _ = writeln!(
            s,
            "{indent}    (polyline (pts (xy 0 2.54) (xy 0.762 1.27)) (stroke (width 0) (type default)) (fill (type none)))"
        );
        let _ = writeln!(
            s,
            "{indent}    (polyline (pts (xy 0 0) (xy 0 2.54)) (stroke (width 0) (type default)) (fill (type none)))"
        );
    }
    let _ = writeln!(s, "{indent}  )");
    let _ = writeln!(s, "{indent}  (symbol \"{sym_id}_1_1\"");
    let pin_rot = if is_gnd { 270 } else { 90 };
    let _ = writeln!(
        s,
        "{indent}    (pin power_in line (at 0 0 {pin_rot}) (length 0) (name \"{esc}\" (effects (font (size 1.27 1.27)))) (number \"1\" (effects (font (size 1.27 1.27)))))"
    );
    let _ = writeln!(s, "{indent}  )");
    let _ = writeln!(s, "{indent})");
    s
}

/// Split horizontal/vertical orthogonal wires at every interior split point (pin/junction)
/// so KiCad 9's strict segment-endpoint connectivity engine connects every tap cleanly.
fn split_orthogonal_wires(
    segs: &[((f64, f64), (f64, f64))],
    pts: &[(f64, f64)],
) -> Vec<((f64, f64), (f64, f64))> {
    const EPS: f64 = 0.02;
    let mut out = Vec::new();
    for &(a, b) in segs {
        if (a.1 - b.1).abs() < EPS {
            let y = a.1;
            let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
            if x1 - x0 < EPS {
                continue;
            }
            let mut xs = vec![x0, x1];
            for &(px, py) in pts {
                if (py - y).abs() < EPS && px > x0 + EPS && px < x1 - EPS {
                    xs.push(px);
                }
            }
            xs.sort_by(|u, v| u.partial_cmp(v).unwrap());
            xs.dedup_by(|u, v| (*u - *v).abs() < EPS);
            for w in xs.windows(2) {
                out.push(((w[0], y), (w[1], y)));
            }
        } else if (a.0 - b.0).abs() < EPS {
            let x = a.0;
            let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
            if y1 - y0 < EPS {
                continue;
            }
            let mut ys = vec![y0, y1];
            for &(px, py) in pts {
                if (px - x).abs() < EPS && py > y0 + EPS && py < y1 - EPS {
                    ys.push(py);
                }
            }
            ys.sort_by(|u, v| u.partial_cmp(v).unwrap());
            ys.dedup_by(|u, v| (*u - *v).abs() < EPS);
            for w in ys.windows(2) {
                out.push(((x, w[0]), (x, w[1])));
            }
        } else {
            out.push((a, b));
        }
    }
    out
}

fn sanitize_filename(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect()
}

pub fn export_kicad_sheet(
    ir: &CanonicalIr,
    sheet_name: Option<&str>,
    hier_path: Option<&str>,
    page_num: usize,
) -> String {
    let empty_hier = BTreeSet::new();
    export_kicad_sheet_inner(ir, sheet_name, hier_path, page_num, &empty_hier, None)
}

fn export_kicad_sheet_inner(
    ir: &CanonicalIr,
    sheet_name: Option<&str>,
    hier_path: Option<&str>,
    page_num: usize,
    hier_signal_nets: &BTreeSet<String>,
    mut custom_power_collector: Option<&mut BTreeMap<String, (String, bool)>>,
) -> String {
    // Option-A Explicit Geometric Mode: emit 100% lossless KiCad 9 schematic preserving
    // verbatim `lib_symbols`, exact coordinates/rotations/mirrors, multi-unit ICs, buses & wires!
    if let Some(es) = match sheet_name {
        Some(sn) => ir.explicit_sheets.iter().find(|s| s.sheet_id == sn),
        None => ir.explicit_sheets.first(),
    } {
        let root_uuid = det_uuid("root", &es.sheet_id);
        let p = hier_path
            .map(|h| h.to_string())
            .unwrap_or_else(|| format!("/{root_uuid}"));
        return export_explicit_kicad_sheet(ir, es, &[("/".to_string(), p)], page_num);
    }

    let mut out = String::new();
    let multi_sheet = ir.views.len() > 1;
    let sheet_key = sheet_name.unwrap_or(&ir.project.name);
    let root_uuid = det_uuid("root", sheet_key);
    let inst_path = hier_path
        .map(|p| p.to_string())
        .unwrap_or_else(|| format!("/{root_uuid}"));
    let sheet_entities: Vec<&EntityIr> = ir
        .entities
        .iter()
        .filter(|e| match sheet_name {
            Some(sn) if multi_sheet => e.props.get("sheet").and_then(|v| v.as_str()) == Some(sn),
            _ => true,
        })
        .collect();
    let sheet_routes: Vec<&SchematicRouteIr> = ir
        .schematic_routes
        .iter()
        .filter(|r| match sheet_name {
            Some(sn) if multi_sheet => r.sheet.as_deref() == Some(sn),
            _ => true,
        })
        .collect();
    let sheet_groups: Vec<&SchematicGroupIr> = ir
        .schematic_groups
        .iter()
        .filter(|g| match sheet_name {
            Some(sn) if multi_sheet => g.sheet.as_deref() == Some(sn),
            _ => true,
        })
        .collect();

    // Auto-select paper size (A4 -> A3 -> A2 -> A1 -> A0) aligned with E11_sheet_frame_fit
    // printable inner frames (10.16mm KiCad sheet border) so designs verified for A2 stay on A2.
    let (mut max_x, mut max_y) = (228.6_f64, 152.4_f64);
    for ent in &sheet_entities {
        if let EntityGeometryIr::Component { body_rect, .. } = &ent.geometry {
            max_x = max_x.max(body_rect.max_x + 10.16);
            max_y = max_y.max(body_rect.max_y + 10.16);
        }
    }
    for r in &sheet_routes {
        for seg in &r.segments {
            max_x = max_x.max(seg.p0.x.max(seg.p1.x) + 10.16);
            max_y = max_y.max(seg.p0.y.max(seg.p1.y) + 10.16);
        }
        for term in &r.terminals {
            max_x = max_x.max(term.pos.x + 10.16);
            max_y = max_y.max(term.pos.y + 10.16);
        }
    }
    for g in &sheet_groups {
        max_x = max_x.max(g.bbox.max_x + 10.16);
        max_y = max_y.max(g.bbox.max_y + 10.16);
    }
    // Real KiCad inner printable frame extents (paper - 10.16mm border)
    let declared_sheet = sheet_name
        .and_then(|sn| ir.views.iter().find(|v| v.id == sn))
        .or_else(|| ir.views.first())
        .map(|v| v.sheet.to_lowercase())
        .unwrap_or_default();
    let min_paper_rank: u8 = if declared_sheet.contains("a0") {
        4
    } else if declared_sheet.contains("a1") {
        3
    } else if declared_sheet.contains("a2") {
        2
    } else if declared_sheet.contains("a3") {
        1
    } else {
        0
    };
    let fit_rank: u8 = if max_x > 830.84 || max_y > 583.84 {
        4
    } else if max_x > 583.84 || max_y > 409.84 {
        3
    } else if max_x > 409.84 || max_y > 286.84 {
        2
    } else if max_x > 286.84 || max_y > 199.84 {
        1
    } else {
        0
    };
    let paper = match min_paper_rank.max(fit_rank) {
        4 => "A0",
        3 => "A1",
        2 => "A2",
        1 => "A3",
        _ => "A4",
    };

    let sheet_title = sheet_name
        .and_then(|sn| ir.views.iter().find(|v| v.id == sn))
        .and_then(|v| v.title.as_deref())
        .unwrap_or(&ir.project.name);

    let _ = writeln!(out, "(kicad_sch");
    let _ = writeln!(out, "  (version 20231120)");
    let _ = writeln!(out, "  (generator \"edl\")");
    let _ = writeln!(out, "  (generator_version \"3.6.0\")");
    let _ = writeln!(out, "  (uuid \"{root_uuid}\")");
    let _ = writeln!(out, "  (paper \"{paper}\")");
    let _ = writeln!(out, "  (title_block");
    let _ = writeln!(out, "    (title \"{}\")", escape_sexpr(sheet_title));
    let _ = writeln!(out, "    (comment 1 \"Generated by EDL v3.6.0\")");
    let _ = writeln!(out, "  )");

    // Identify all nets using native KiCad `(power)` symbols anywhere in the schematic project
    // (because KiCad power symbols carry a `power_in` pin and must be driven by a `power_out` pin for 0-error ERC).
    let mut power_symbol_nets: BTreeSet<String> = BTreeSet::new();
    for r in &ir.schematic_routes {
        for t in &r.terminals {
            if t.kind == "gnd_symbol" || t.kind == "power_symbol" {
                power_symbol_nets.insert(t.label.clone());
            }
        }
    }

    // Identify:
    // (a) the first Ground (or Passive fallback) pin per ground net so KiCad 9 ERC sees GND as driven, and
    // (b) the first Passive pin on any series-propagated / power-symbol net that feeds a PowerIn pin
    //     without a direct PowerOut pin, eliminating false `power_pin_not_driven` errors!
    let mut gnd_driver_pins: BTreeSet<String> = BTreeSet::new();
    for rel in &ir.relations {
        if rel.is_ground {
            let mut promoted = false;
            let mut first_passive: Option<String> = None;
            for full_pin in &rel.connects {
                if let Some((cid, pid)) = full_pin.split_once('.') {
                    if let Some(ent) = ir.entities.iter().find(|e| e.id == cid) {
                        if let EntityGeometryIr::Component { pins, .. } = &ent.geometry {
                            if let Some(p) = pins
                                .iter()
                                .find(|p| p.name == pid || p.pin_code.as_deref() == Some(pid))
                            {
                                if p.role == PinRole::Ground {
                                    gnd_driver_pins.insert(format!("{cid}.{}", p.name));
                                    promoted = true;
                                    break;
                                } else if p.role == PinRole::Passive && first_passive.is_none() {
                                    first_passive = Some(format!("{cid}.{}", p.name));
                                }
                            }
                        }
                    }
                }
            }
            if !promoted {
                if let Some(fp) = first_passive {
                    gnd_driver_pins.insert(fp);
                }
            }
        } else {
            let mut has_direct_pwr_out = false;
            let mut has_pwr_in = power_symbol_nets.contains(&rel.id);
            let mut first_passive: Option<String> = None;
            for full_pin in &rel.connects {
                if let Some((cid, pid)) = full_pin.split_once('.') {
                    if let Some(ent) = ir.entities.iter().find(|e| e.id == cid) {
                        if let EntityGeometryIr::Component { pins, .. } = &ent.geometry {
                            if let Some(p) = pins
                                .iter()
                                .find(|p| p.name == pid || p.pin_code.as_deref() == Some(pid))
                            {
                                match p.role {
                                    PinRole::PowerOut => has_direct_pwr_out = true,
                                    PinRole::PowerIn => has_pwr_in = true,
                                    PinRole::Passive if first_passive.is_none() => {
                                        first_passive = Some(format!("{cid}.{}", p.name));
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
            if has_pwr_in && !has_direct_pwr_out {
                if let Some(fp) = first_passive {
                    gnd_driver_pins.insert(fp);
                }
            }
        }
    }

    // Collect unique native KiCad `(power)` symbols needed on THIS sheet: net_name -> is_gnd
    let mut sheet_power_syms: BTreeMap<String, bool> = BTreeMap::new();
    for r in &sheet_routes {
        for t in &r.terminals {
            if t.kind == "gnd_symbol" {
                sheet_power_syms.insert(t.label.clone(), true);
            } else if t.kind == "power_symbol" {
                sheet_power_syms.entry(t.label.clone()).or_insert(false);
            }
        }
    }

    // Pre-scan which sheet entities match verbatim KiCad 9 system or project library symbols (exact pin-tip & pin-code parity!)
    // and collect which nets already have a real KiCad `power_out` driver pin (so we only add `power:PWR_FLAG`
    // to power/ground rails that genuinely need one in KiCad 9 ERC!).
    let sheet_extra_libs = collect_extra_symbol_libs(ir);
    let mut verbatim_entities: BTreeMap<String, String> = BTreeMap::new();
    let mut verbatim_raw_cache: BTreeMap<String, String> = BTreeMap::new();
    let mut verbatim_hidden_pins: BTreeMap<String, Vec<(String, f64, f64, bool)>> = BTreeMap::new();
    let mut kicad_power_out_pins: std::collections::BTreeSet<(String, String)> =
        std::collections::BTreeSet::new();
    let mut kicad_power_in_pins: std::collections::BTreeSet<(String, String)> =
        std::collections::BTreeSet::new();
    for ent in &sheet_entities {
        let EntityGeometryIr::Component {
            lib_id,
            orient_deg,
            mirror,
            unit,
            symbol_origin,
            pins,
            ..
        } = &ent.geometry
        else {
            continue;
        };
        if let (Some(lid), Some(orig)) = (lib_id, symbol_origin) {
            if let Ok(ksym) = crate::domains::elec::kicad_sym::load_symbol(lid, &sheet_extra_libs) {
                let u = unit.unwrap_or(1);
                // Only use verbatim system symbol when single-unit (avoids KiCad `missing_power_pin`
                // on multi-unit op-amps like LM358 when only unit A is placed without power unit C!)
                let unit_ok = ksym.unit_count <= 1;
                let mir = match mirror.as_deref() {
                    Some("x") => Some(crate::domains::elec::kicad_sym::SymMirror::X),
                    Some("y") => Some(crate::domains::elec::kicad_sym::SymMirror::Y),
                    _ => None,
                };
                let sys_pins: Vec<_> = ksym
                    .pins
                    .iter()
                    .filter(|p| (p.unit == 0 || p.unit == u) && !p.hide)
                    .collect();
                let pins_match = unit_ok
                    && sys_pins.len() == pins.len()
                    && pins.iter().all(|ep| {
                        let ecode = ep.pin_code.as_deref().unwrap_or("");
                        sys_pins.iter().any(|sp| {
                            if !ecode.is_empty() && sp.number != ecode {
                                return false;
                            }
                            let wp = crate::domains::elec::kicad_sym::local_to_world(
                                orig.x, orig.y, sp.x, sp.y, *orient_deg, mir,
                            );
                            (wp.x - ep.tip_point.x).abs() <= 0.15
                                && (wp.y - ep.tip_point.y).abs() <= 0.15
                        })
                    });
                if pins_match {
                    if let Some(raw) = verbatim_raw_cache.get(lid).cloned().or_else(|| {
                        let r = crate::domains::elec::kicad_sym::load_raw_symbol_sexpr(lid, &sheet_extra_libs)?;
                        verbatim_raw_cache.insert(lid.clone(), r.clone());
                        Some(r)
                    }) {
                        let _ = raw;
                        verbatim_entities.insert(ent.id.clone(), lid.clone());
                        // Track hidden pins on verbatim KiCad symbols (e.g. third-party vendor libs with
                        // hidden `passive` NC pins) so we emit `(pin ...)` + `(no_connect ...)` for 0 ERC errors!
                        let mut hidden_entries: Vec<(String, f64, f64, bool)> = Vec::new();
                        for hp in ksym.pins.iter().filter(|p| (p.unit == 0 || p.unit == u) && p.hide) {
                            let wp = crate::domains::elec::kicad_sym::local_to_world(
                                orig.x, orig.y, hp.x, hp.y, *orient_deg, mir,
                            );
                            let name_up = hp.name.to_ascii_uppercase();
                            let needs_nc = hp.etype != "no_connect"
                                && hp.etype != "power_in"
                                && hp.etype != "power_out"
                                && (name_up == "NC"
                                    || name_up == "DNC"
                                    || name_up == "~"
                                    || name_up.starts_with("NC_")
                                    || name_up.ends_with("_NC")
                                    || hp.etype == "passive");
                            hidden_entries.push((hp.number.clone(), wp.x, wp.y, needs_nc));
                        }
                        if !hidden_entries.is_empty() {
                            verbatim_hidden_pins.insert(ent.id.clone(), hidden_entries);
                        }
                        for sp in &sys_pins {
                            if sp.etype == "power_out" {
                                kicad_power_out_pins.insert((ent.id.clone(), sp.number.clone()));
                            } else if sp.etype == "power_in" {
                                kicad_power_in_pins.insert((ent.id.clone(), sp.number.clone()));
                            }
                        }
                        continue;
                    }
                }
            }
        }
        // Synthesized `EDL:*` symbols emit `PowerOut`, `Ground`, and promoted `gnd_driver_pins` as KiCad `power_out`!
        for p in pins {
            let code = p.pin_code.clone().unwrap_or_else(|| p.number.to_string());
            let is_promoted = gnd_driver_pins.contains(&format!("{}.{}", ent.id, p.name));
            if matches!(p.role, PortRole::PowerOut | PortRole::Ground) || is_promoted {
                kicad_power_out_pins.insert((ent.id.clone(), code));
            } else if p.role == PortRole::PowerIn {
                kicad_power_in_pins.insert((ent.id.clone(), code));
            }
        }
    }

    // Determine which sheet nets need a `power:PWR_FLAG` (have KiCad `power_in` pins or power/GND symbols
    // but NO KiCad `power_out` pin driving them across the ENTIRE project — attach once on the first sheet
    // that routes that net!).
    let mut nets_needing_pwr_flag: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    if !verbatim_entities.is_empty() {
        let mut first_sheet_for_net: BTreeMap<String, String> = BTreeMap::new();
        for r in &ir.schematic_routes {
            if !r.terminals.is_empty() || !r.segments.is_empty() {
                let sk = r.sheet.as_deref().unwrap_or("Main").to_string();
                first_sheet_for_net.entry(r.net_id.clone()).or_insert(sk);
            }
        }
        let mut pin_lookup: BTreeMap<(String, String), String> = BTreeMap::new();
        for ent in &ir.entities {
            if let EntityGeometryIr::Component {
                lib_id,
                symbol_origin,
                unit,
                pins,
                ..
            } = &ent.geometry
            {
                let is_verb = verbatim_entities.contains_key(&ent.id)
                    || (lib_id.is_some() && symbol_origin.is_some());
                if !sheet_entities.iter().any(|se| se.id == ent.id) {
                    if is_verb {
                        if let Some(lid) = lib_id {
                            if let Ok(ksym) = crate::domains::elec::kicad_sym::load_symbol(lid, &sheet_extra_libs) {
                                let u = unit.unwrap_or(1);
                                for sp in ksym.pins.iter().filter(|p| (p.unit == 0 || p.unit == u) && !p.hide) {
                                    if sp.etype == "power_out" {
                                        kicad_power_out_pins.insert((ent.id.clone(), sp.number.clone()));
                                    } else if sp.etype == "power_in" {
                                        kicad_power_in_pins.insert((ent.id.clone(), sp.number.clone()));
                                    }
                                }
                            }
                        }
                    } else {
                        for p in pins {
                            let code = p.pin_code.clone().unwrap_or_else(|| p.number.to_string());
                            let is_promoted = gnd_driver_pins.contains(&format!("{}.{}", ent.id, p.name));
                            if matches!(p.role, PortRole::PowerOut | PortRole::Ground) || is_promoted {
                                kicad_power_out_pins.insert((ent.id.clone(), code));
                            } else if p.role == PortRole::PowerIn {
                                kicad_power_in_pins.insert((ent.id.clone(), code));
                            }
                        }
                    }
                }
                for p in pins {
                    let code = p.pin_code.clone().unwrap_or_else(|| p.number.to_string());
                    pin_lookup.insert((ent.id.clone(), p.name.clone()), code.clone());
                    pin_lookup.insert((ent.id.clone(), code.clone()), code);
                }
            }
        }
        let this_sheet_key = sheet_name.unwrap_or("Main");
        for rel in &ir.relations {
            let mut has_pwr_in = false;
            let mut has_pwr_out = false;
            for conn in &rel.connects {
                if let Some((cid, pname)) = conn.split_once('.') {
                    if let Some(code) = pin_lookup.get(&(cid.to_string(), pname.to_string())) {
                        if kicad_power_out_pins.contains(&(cid.to_string(), code.clone())) {
                            has_pwr_out = true;
                        }
                        if kicad_power_in_pins.contains(&(cid.to_string(), code.clone())) {
                            has_pwr_in = true;
                        }
                    }
                }
            }
            let has_pwr_term = sheet_routes.iter().any(|r| {
                r.net_id == rel.id
                    && r.terminals
                        .iter()
                        .any(|t| t.kind == "gnd_symbol" || t.kind == "power_symbol")
            });
            let is_first_sheet = first_sheet_for_net
                .get(&rel.id)
                .map(|s| s == this_sheet_key)
                .unwrap_or(true);
            if (has_pwr_in || has_pwr_term) && !has_pwr_out && is_first_sheet {
                nets_needing_pwr_flag.insert(rel.id.clone());
            }
        }
    }

    // 1. Embedded lib_symbols (verbatim KiCad 9 system symbols + fallback synthesized symbols)
    let _ = writeln!(out, "  (lib_symbols");
    let mut emitted_lib_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut has_pwr_flag_lib = false;
    if !nets_needing_pwr_flag.is_empty() {
        if let Some(raw_flg) =
            crate::domains::elec::kicad_sym::load_raw_symbol_sexpr("power:PWR_FLAG", &[])
        {
            emitted_lib_ids.insert("power:PWR_FLAG".to_string());
            has_pwr_flag_lib = true;
            for line in raw_flg.lines() {
                let _ = writeln!(out, "    {line}");
            }
        }
    }
    let mut sheet_custom_power_ids: BTreeSet<String> = BTreeSet::new();
    for (pnet, &is_gnd) in &sheet_power_syms {
        // KiCad 9 symbol names cannot contain '/' (hierarchical net paths); sanitize symbol ID
        // while keeping the exact electrical net path on the pin name and Value property!
        let sym_id_raw = if pnet.contains('/') {
            pnet.trim_start_matches('/').replace('/', "_")
        } else {
            pnet.clone()
        };
        let full_pwr_id = format!("power:{sym_id_raw}");
        if !pnet.contains('/') {
            if let Some(raw_pwr) = crate::domains::elec::kicad_sym::load_raw_symbol_sexpr(&full_pwr_id, &[]) {
                emitted_lib_ids.insert(full_pwr_id);
                for line in raw_pwr.lines() {
                    let _ = writeln!(out, "    {line}");
                }
                continue;
            }
        }
        if let Some(coll) = custom_power_collector.as_deref_mut() {
            // Project-dir export: emit into dedicated local `edl_power.kicad_sym` library (0 ERC warnings!)
            coll.insert(sym_id_raw.clone(), (pnet.clone(), is_gnd));
            sheet_custom_power_ids.insert(sym_id_raw.clone());
            emitted_lib_ids.insert(format!("edl_power:{sym_id_raw}"));
            out.push_str(&format_custom_power_symbol(
                Some("edl_power"),
                &sym_id_raw,
                pnet,
                is_gnd,
                "    ",
            ));
        } else {
            emitted_lib_ids.insert(full_pwr_id);
            out.push_str(&format_custom_power_symbol(
                Some("power"),
                &sym_id_raw,
                pnet,
                is_gnd,
                "    ",
            ));
        }
    }
    for ent in &sheet_entities {
        let EntityGeometryIr::Component {
            category,
            value,
            hide_pin_names,
            symbol_prims,
            body_rect,
            pins,
            ..
        } = &ent.geometry
        else {
            continue;
        };

        if let Some(lid) = verbatim_entities.get(&ent.id) {
            if !emitted_lib_ids.contains(lid) {
                emitted_lib_ids.insert(lid.clone());
                if let Some(raw_sym) = verbatim_raw_cache.get(lid) {
                    for line in raw_sym.lines() {
                        let _ = writeln!(out, "    {line}");
                    }
                }
            }
            continue;
        }

        let sym_name = format!("EDL:{}", ent.id);
        let cx = snap254(body_rect.center().x);
        let cy = snap254(body_rect.center().y);
        // KiCad lib_symbol uses Y-up relative to symbol center
        let ly_bot = -(body_rect.max_y - cy);
        let ly_top = -(body_rect.min_y - cy);

        let graphic = if let Some(ref prims) = symbol_prims {
            crate::domains::elec::symbols::SymbolGraphic {
                primitives: prims.clone(),
                hide_pin_names: *hide_pin_names,
            }
        } else {
            build_symbol_graphic(category, *body_rect, pins)
        };

        let _ = writeln!(out, "    (symbol \"{sym_name}\"");
        if graphic.hide_pin_names {
            let _ = writeln!(out, "      (pin_names (offset 1.016) hide)");
        } else {
            let _ = writeln!(out, "      (pin_names (offset 1.016))");
        }
        let _ = writeln!(out, "      (exclude_from_sim no)");
        let _ = writeln!(out, "      (in_bom yes)");
        let _ = writeln!(out, "      (on_board yes)");
        let _ = writeln!(
            out,
            "      (property \"Reference\" \"{}\" (at 0 {:.2} 0) (effects (font (size 1.27 1.27))))",
            prefix_of(&ent.id),
            ly_top + 2.54
        );
        let _ = writeln!(
            out,
            "      (property \"Value\" \"{}\" (at 0 {:.2} 0) (effects (font (size 1.27 1.27))))",
            escape_sexpr(value),
            ly_bot - 2.54
        );
        let _ = writeln!(
            out,
            "      (property \"Footprint\" \"\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"
        );
        let _ = writeln!(
            out,
            "      (property \"Datasheet\" \"\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"
        );
        let _ = writeln!(
            out,
            "      (property \"Description\" \"{}\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            escape_sexpr(category)
        );

        // Symbol graphics sub-unit (real IEEE/IEC primitives in Y-up symbol-local mm)
        let _ = writeln!(out, "      (symbol \"{}_0_1\"", ent.id);
        for prim in &graphic.primitives {
            match prim {
                SymPrim::Rect { rect, filled, stroke_mm } => {
                    let fill_ty = if *filled { "background" } else { "none" };
                    let _ = writeln!(
                        out,
                        "        (rectangle (start {:.2} {:.2}) (end {:.2} {:.2}) (stroke (width {:.3}) (type default)) (fill (type {fill_ty})))",
                        rect.min_x - cx,
                        -(rect.min_y - cy),
                        rect.max_x - cx,
                        -(rect.max_y - cy),
                        stroke_mm
                    );
                }
                SymPrim::Polyline { pts, filled, stroke_mm } => {
                    let fill_ty = if *filled { "background" } else { "none" };
                    let pts_s = pts
                        .iter()
                        .map(|p| format!("(xy {:.2} {:.2})", p.x - cx, -(p.y - cy)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let _ = writeln!(
                        out,
                        "        (polyline (pts {pts_s}) (stroke (width {:.3}) (type default)) (fill (type {fill_ty})))",
                        stroke_mm
                    );
                }
                SymPrim::Circle { center, radius, filled, stroke_mm } => {
                    let fill_ty = if *filled { "background" } else { "none" };
                    let _ = writeln!(
                        out,
                        "        (circle (center {:.2} {:.2}) (radius {:.2}) (stroke (width {:.3}) (type default)) (fill (type {fill_ty})))",
                        center.x - cx,
                        -(center.y - cy),
                        radius,
                        stroke_mm
                    );
                }
                SymPrim::Mark { pos, text } => {
                    let _ = writeln!(
                        out,
                        "        (text \"{}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27))))",
                        escape_sexpr(text),
                        pos.x - cx,
                        -(pos.y - cy)
                    );
                }
            }
        }
        let _ = writeln!(out, "      )");

        // Symbol pins sub-unit
        let _ = writeln!(out, "      (symbol \"{}_1_1\"", ent.id);
        let mut gnd_driven_names: BTreeSet<String> = BTreeSet::new();
        for p in pins {
            let code = p.pin_code.clone().unwrap_or_else(|| p.number.to_string());
            let full_key = format!("{}.{}", ent.id, p.name);
            let alt_key = format!("{}.{}#{}", ent.id, p.name, code);
            let is_drv = !gnd_driven_names.contains(&p.name)
                && (gnd_driver_pins.contains(&full_key) || gnd_driver_pins.contains(&alt_key));
            if is_drv {
                gnd_driven_names.insert(p.name.clone());
            }
            let etype = kicad_pin_etype(p.role, is_drv);
            let px = p.tip_point.x - cx;
            let py = -(p.tip_point.y - cy);
            let len = p.tip_point.dist(p.body_point);
            let rot = match p.side {
                Side::West => 0,
                Side::East => 180,
                Side::North => 270,
                Side::South => 90,
            };
            let _ = writeln!(
                out,
                "        (pin {etype} line (at {:.2} {:.2} {rot}) (length {:.2}) (name \"{}\" (effects (font (size 1.016 1.016)))) (number \"{}\" (effects (font (size 1.016 1.016)))))",
                px,
                py,
                len,
                escape_sexpr(&p.name),
                escape_sexpr(&code)
            );
        }
        let _ = writeln!(out, "      )");
        let _ = writeln!(out, "    )");
    }
    let _ = writeln!(out, "  )");

    // 1b. Native KiCad Zone Frames (Dashed Blue/Red), Subzones, Section Titles, Notes & Isolation Dividers
    for (g_idx, grp) in sheet_groups.iter().enumerate() {
        let stroke_ty = if grp.border.as_deref() == Some("solid") {
            "solid"
        } else {
            "dash"
        };
        let title_upper = grp
            .title
            .as_deref()
            .unwrap_or(&grp.name)
            .to_ascii_uppercase();
        let color_key = grp.color.as_deref().unwrap_or_else(|| {
            if title_upper.contains("ISOLAT") || title_upper.contains("GALVANIC") {
                "red"
            } else {
                "blue"
            }
        });
        let (stroke_rgb, title_rgb) = match color_key {
            "red" => ("153 27 27", "153 27 27"),
            "amber" | "orange" => ("180 83 9", "180 83 9"),
            "green" => ("21 128 61", "21 128 61"),
            "slate" | "gray" => ("71 85 105", "51 65 85"),
            _ => ("37 99 235", "29 78 216"),
        };
        let gu = det_uuid("zone_rect", &format!("{sheet_key}_{g_idx}_{}", grp.name));
        let _ = writeln!(
            out,
            "  (rectangle (start {:.2} {:.2}) (end {:.2} {:.2}) (stroke (width 0.30) (type {stroke_ty}) (color {stroke_rgb} 1)) (fill (type none)) (uuid \"{gu}\"))",
            grp.bbox.min_x, grp.bbox.min_y, grp.bbox.max_x, grp.bbox.max_y
        );
        let label_text = grp.title.as_deref().unwrap_or(&grp.name);
        let tu = det_uuid("zone_title", &format!("{sheet_key}_{g_idx}_{}", grp.name));
        let _ = writeln!(
            out,
            "  (text \"{}\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 2.032 2.032) (bold yes) (color {title_rgb} 1)) (justify left top)) (uuid \"{tu}\"))",
            escape_sexpr(label_text),
            grp.bbox.min_x + 3.0,
            grp.bbox.min_y + 2.0
        );

        for (sz_idx, sz) in grp.subzones.iter().enumerate() {
            let szu = det_uuid("subzone_rect", &format!("{sheet_key}_{g_idx}_{sz_idx}_{}", sz.title));
            let _ = writeln!(
                out,
                "  (rectangle (start {:.2} {:.2}) (end {:.2} {:.2}) (stroke (width 0.18) (type dash) (color 100 116 139 0.65)) (fill (type none)) (uuid \"{szu}\"))",
                sz.bbox.min_x, sz.bbox.min_y, sz.bbox.max_x, sz.bbox.max_y
            );
            let sztu = det_uuid("subzone_title", &format!("{sheet_key}_{g_idx}_{sz_idx}_{}", sz.title));
            let _ = writeln!(
                out,
                "  (text \"{}\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27) (bold yes) (color {title_rgb} 0.9)) (justify bottom)) (uuid \"{sztu}\"))",
                escape_sexpr(&sz.title),
                sz.bbox.center().x,
                sz.bbox.max_y - 1.20
            );
        }

        if !grp.notes.is_empty() {
            let note_h = (grp.notes.len() as f64) * 3.4 + 2.0;
            let ny0 = grp.bbox.max_y - note_h - 1.5;
            let nx0 = grp.bbox.min_x + 3.5;
            let joined = grp.notes.join("\\n");
            let ntu = det_uuid("zone_note_txt", &format!("{sheet_key}_{g_idx}"));
            let _ = writeln!(
                out,
                "  (text \"{}\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27) (color 71 85 105 1)) (justify left top)) (uuid \"{ntu}\"))",
                escape_sexpr(&joined),
                nx0,
                ny0
            );
        }
    }

    // 1c. Schematic Dividers / Galvanic Isolation Barrier Lines
    for (d_idx, dv) in ir
        .schematic_dividers
        .iter()
        .filter(|d| match sheet_name {
            Some(sn) if multi_sheet => d.sheet.as_deref() == Some(sn),
            _ => true,
        })
        .enumerate()
    {
        let rgb = match dv.color.as_deref() {
            Some("blue") => "37 99 235",
            Some("amber") | Some("orange") => "217 119 6",
            Some("green") => "21 128 61",
            _ => "185 28 28",
        };
        let du = det_uuid("divider_line", &format!("{sheet_key}_{d_idx}"));
        let _ = writeln!(
            out,
            "  (polyline (pts (xy {:.2} {:.2}) (xy {:.2} {:.2})) (stroke (width 0.45) (type dash) (color {rgb} 1)) (uuid \"{du}\"))",
            dv.from.x, dv.from.y, dv.to.x, dv.to.y
        );
        if let Some(ref lbl) = dv.label {
            let dtu = det_uuid("divider_txt", &format!("{sheet_key}_{d_idx}"));
            let lx = (dv.from.x + dv.to.x) * 0.5;
            let ly = dv.from.y.max(dv.to.y) - 3.0;
            let _ = writeln!(
                out,
                "  (text \"{}\" (exclude_from_sim no) (at {:.2} {:.2} 0) (effects (font (size 1.40 1.40) (bold yes) (color {rgb} 1)) (justify bottom)) (uuid \"{dtu}\"))",
                escape_sexpr(lbl),
                lx,
                ly
            );
        }
    }

    // 2. Placed symbol instances
    for ent in &sheet_entities {
        let EntityGeometryIr::Component {
            value,
            footprint,
            orient_deg,
            mirror,
            unit,
            symbol_origin,
            body_rect,
            pins,
            ..
        } = &ent.geometry
        else {
            continue;
        };

        let (sym_name, at_x, at_y, at_rot, mirror_opt, unit_num) =
            if let (Some(lid), Some(orig)) = (verbatim_entities.get(&ent.id), symbol_origin) {
                (
                    lid.clone(),
                    orig.x,
                    orig.y,
                    *orient_deg,
                    mirror.as_deref(),
                    unit.unwrap_or(1),
                )
            } else {
                (
                    format!("EDL:{}", ent.id),
                    snap254(body_rect.center().x),
                    snap254(body_rect.center().y),
                    0,
                    None,
                    1,
                )
            };
        let cx = snap254(body_rect.center().x);
        let cy = snap254(body_rect.center().y);
        let u = det_uuid("sym", &ent.id);

        let _ = writeln!(out, "  (symbol");
        let _ = writeln!(out, "    (lib_id \"{}\")", escape_sexpr(&sym_name));
        let _ = writeln!(out, "    (at {:.2} {:.2} {at_rot})", at_x, at_y);
        if let Some(m) = mirror_opt {
            let _ = writeln!(out, "    (mirror {m})");
        }
        let _ = writeln!(out, "    (unit {unit_num})");
        let _ = writeln!(out, "    (exclude_from_sim no)");
        let _ = writeln!(out, "    (in_bom yes)");
        let _ = writeln!(out, "    (on_board yes)");
        let _ = writeln!(out, "    (dnp no)");
        let _ = writeln!(out, "    (uuid \"{u}\")");
        // KiCad-native RefDes/Value placement:
        // - In KiCad 9, symbol property angle is RELATIVE to symbol orientation: when a symbol is rotated
        //   90 or 270 deg, properties MUST specify angle 90 so text renders HORIZONTALLY on the page!
        // - Vertical narrow 2-pin passives (North/South pins): RefDes + Value cleanly stacked to the RIGHT.
        // - Horizontal 2-pin passives (West/East pins): RefDes cleanly ABOVE, Value cleanly BELOW.
        // - All other symbols: RefDes above top edge, Value below bottom edge, clearing North/South pins.
        let prop_rot = if at_rot.rem_euclid(180) != 0 { 90 } else { 0 };
        let is_vertical_2pin = pins.len() == 2
            && pins.iter().all(|p| matches!(p.side, Side::North | Side::South))
            && body_rect.width() <= 8.5;
        let is_horizontal_2pin = pins.len() == 2
            && pins.iter().all(|p| matches!(p.side, Side::West | Side::East))
            && body_rect.depth() <= 8.5;
        let eff_rot = (at_rot + prop_rot).rem_euclid(360);
        let right_extend_just = if eff_rot == 180 {
            " (justify right)"
        } else {
            " (justify left)"
        };
        let (ref_x, ref_y, ref_just, val_x, val_y, val_just) = if is_vertical_2pin {
            // In KiCad 9, property effective rotation is (at_rot + prop_rot) mod 360:
            //   - at_rot = 0,   prop_rot = 0  => 0 deg   (unflipped) -> justify left extends rightward
            //   - at_rot = 270, prop_rot = 90 => 360=0   (unflipped) -> justify left extends rightward
            //   - at_rot = 90,  prop_rot = 90 => 180 deg (auto-flipped by KiCad!) -> justify right extends rightward
            //   - at_rot = 180, prop_rot = 0  => 180 deg (auto-flipped by KiCad!) -> justify right extends rightward
            (
                body_rect.max_x + 1.8,
                cy - 1.27,
                right_extend_just,
                body_rect.max_x + 1.8,
                cy + 1.27,
                right_extend_just,
            )
        } else if is_horizontal_2pin {
            (
                cx,
                body_rect.min_y - 2.8,
                "",
                cx,
                body_rect.max_y + 2.8,
                "",
            )
        } else {
            let max_north_x = pins
                .iter()
                .filter(|p| p.side == Side::North)
                .map(|p| p.body_point.x)
                .fold(f64::NEG_INFINITY, f64::max);
            let max_south_x = pins
                .iter()
                .filter(|p| p.side == Side::South)
                .map(|p| p.body_point.x)
                .fold(f64::NEG_INFINITY, f64::max);
            let (rx, rj) = if max_north_x.is_finite() {
                (max_north_x + 2.54, right_extend_just)
            } else {
                (cx, "")
            };
            let (vx, vj) = if max_south_x.is_finite() {
                (max_south_x + 2.54, right_extend_just)
            } else {
                (cx, "")
            };
            (rx, body_rect.min_y - 2.0, rj, vx, body_rect.max_y + 2.0, vj)
        };
        let _ = writeln!(
            out,
            "    (property \"Reference\" \"{}\" (at {:.2} {:.2} {prop_rot}) (effects (font (size 1.27 1.27)){ref_just}))",
            escape_sexpr(&ent.id),
            ref_x,
            ref_y
        );
        let _ = writeln!(
            out,
            "    (property \"Value\" \"{}\" (at {:.2} {:.2} {prop_rot}) (effects (font (size 1.27 1.27)){val_just}))",
            escape_sexpr(value),
            val_x,
            val_y
        );
        let _ = writeln!(
            out,
            "    (property \"Footprint\" \"{}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            escape_sexpr(footprint.as_deref().unwrap_or("")),
            cx,
            cy
        );
        let _ = writeln!(
            out,
            "    (property \"Datasheet\" \"\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            cx, cy
        );
        // Stable EDL identity: survives re-annotation / Reference edits in KiCad, used by `edl sync`.
        let _ = writeln!(
            out,
            "    (property \"EDL_ID\" \"{}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            escape_sexpr(&ent.id),
            cx,
            cy
        );
        for p in pins {
            let code = p.pin_code.clone().unwrap_or_else(|| p.number.to_string());
            let pu = det_uuid("pin", &format!("{}.{}", ent.id, code));
            let _ = writeln!(out, "    (pin \"{}\" (uuid \"{pu}\"))", escape_sexpr(&code));
        }
        if let Some(hlist) = verbatim_hidden_pins.get(&ent.id) {
            for (hcode, _, _, _) in hlist {
                let pu = det_uuid("pin", &format!("{}.{}", ent.id, hcode));
                let _ = writeln!(out, "    (pin \"{}\" (uuid \"{pu}\"))", escape_sexpr(hcode));
            }
        }
        let _ = writeln!(out, "    (instances");
        let _ = writeln!(out, "      (project \"{}\"", escape_sexpr(&ir.project.name));
        let _ = writeln!(
            out,
            "        (path \"{inst_path}\" (reference \"{}\") (unit {unit_num}))",
            escape_sexpr(&ent.id)
        );
        let _ = writeln!(out, "      )");
        let _ = writeln!(out, "    )");
        let _ = writeln!(out, "  )");
    }

    // 2b. Explicit No-Connect markers (prevents KiCad ERC pin_not_connected errors!)
    let mut emitted_nc_pts: BTreeSet<(i64, i64)> = BTreeSet::new();
    for ent in &sheet_entities {
        if let EntityGeometryIr::Component { pins, .. } = &ent.geometry {
            for p in pins.iter().filter(|p| p.no_connect) {
                let code = p.pin_code.clone().unwrap_or_else(|| p.number.to_string());
                let key = ((p.tip_point.x * 100.0).round() as i64, (p.tip_point.y * 100.0).round() as i64);
                if emitted_nc_pts.insert(key) {
                    let ncu = det_uuid("nc", &format!("{}.{}", ent.id, code));
                    let _ = writeln!(
                        out,
                        "  (no_connect (at {:.2} {:.2}) (uuid \"{ncu}\"))",
                        p.tip_point.x, p.tip_point.y
                    );
                }
            }
            if let Some(hlist) = verbatim_hidden_pins.get(&ent.id) {
                for (hcode, hx, hy, needs_nc) in hlist {
                    if *needs_nc {
                        let key = ((*hx * 100.0).round() as i64, (*hy * 100.0).round() as i64);
                        if emitted_nc_pts.insert(key) {
                            let ncu = det_uuid("nc_hidden", &format!("{}.{}", ent.id, hcode));
                            let _ = writeln!(
                                out,
                                "  (no_connect (at {:.2} {:.2}) (uuid \"{ncu}\"))",
                                hx, hy
                            );
                        }
                    }
                }
            }
        }
    }

    // 3. Orthogonal wires, junctions, native KiCad `(power)` symbols, and net labels
    let mut pwr_idx = 0usize;
    for (r_idx, route) in sheet_routes.iter().enumerate() {
        for (s_idx, seg) in route.segments.iter().enumerate() {
            let wu = det_uuid("wire", &format!("{r_idx}_{s_idx}"));
            let _ = writeln!(
                out,
                "  (wire (pts (xy {:.2} {:.2}) (xy {:.2} {:.2})) (stroke (width 0) (type default)) (uuid \"{wu}\"))",
                seg.p0.x, seg.p0.y, seg.p1.x, seg.p1.y
            );
        }
        for (j_idx, jpt) in route.junctions.iter().enumerate() {
            let ju = det_uuid("junc", &format!("{r_idx}_{j_idx}"));
            let _ = writeln!(
                out,
                "  (junction (at {:.2} {:.2}) (diameter 0) (color 0 0 0 0) (uuid \"{ju}\"))",
                jpt.x, jpt.y
            );
        }
        if let Some(lp) = route.label_pos {
            let lu = det_uuid("lbl", &route.net_id);
            let _ = writeln!(
                out,
                "  (label \"{}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (justify left bottom)) (uuid \"{lu}\"))",
                escape_sexpr(&route.net_id),
                lp.x,
                lp.y
            );
        }
        // Emit native KiCad `(power)` symbol instances for GND / supply rails,
        // `(global_label ...)` for cross-sheet signals, and crisp `(label ...)` for local stubs!
        for (t_idx, term) in route.terminals.iter().enumerate() {
            if term.kind == "gnd_symbol" || term.kind == "power_symbol" {
                pwr_idx += 1;
                let is_gnd = term.kind == "gnd_symbol";
                let esc = escape_sexpr(&term.label);
                let sym_id_raw = if term.label.contains('/') {
                    term.label.trim_start_matches('/').replace('/', "_")
                } else {
                    term.label.clone()
                };
                let sym_id = escape_sexpr(&sym_id_raw);
                let pwr_ref = format!("#PWR{page_num:02}{pwr_idx:03}");
                let pu = det_uuid("pwr_sym", &format!("{sheet_key}_{r_idx}_{t_idx}_{}", term.label));
                let pin_u = det_uuid("pwr_pin", &format!("{sheet_key}_{r_idx}_{t_idx}_{}", term.label));
                let val_y = if is_gnd {
                    term.pos.y + 3.81
                } else {
                    term.pos.y - 3.556
                };
                let ref_y = if is_gnd {
                    term.pos.y + 6.35
                } else {
                    term.pos.y + 3.81
                };
                let lib_prefix = if sheet_custom_power_ids.contains(&sym_id_raw) {
                    "edl_power"
                } else {
                    "power"
                };
                let _ = writeln!(out, "  (symbol");
                let _ = writeln!(out, "    (lib_id \"{lib_prefix}:{sym_id}\")");
                let _ = writeln!(out, "    (at {:.2} {:.2} 0)", term.pos.x, term.pos.y);
                let _ = writeln!(out, "    (unit 1)");
                let _ = writeln!(out, "    (exclude_from_sim no)");
                let _ = writeln!(out, "    (in_bom no)");
                let _ = writeln!(out, "    (on_board no)");
                let _ = writeln!(out, "    (dnp no)");
                let _ = writeln!(out, "    (uuid \"{pu}\")");
                let _ = writeln!(
                    out,
                    "    (property \"Reference\" \"{pwr_ref}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                    term.pos.x, ref_y
                );
                let _ = writeln!(
                    out,
                    "    (property \"Value\" \"{esc}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27))))",
                    term.pos.x, val_y
                );
                let _ = writeln!(
                    out,
                    "    (property \"Footprint\" \"\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                    term.pos.x, term.pos.y
                );
                let _ = writeln!(
                    out,
                    "    (property \"Datasheet\" \"\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                    term.pos.x, term.pos.y
                );
                let _ = writeln!(out, "    (pin \"1\" (uuid \"{pin_u}\"))");
                let _ = writeln!(out, "    (instances");
                let _ = writeln!(out, "      (project \"{}\"", escape_sexpr(&ir.project.name));
                let _ = writeln!(
                    out,
                    "        (path \"{inst_path}\" (reference \"{pwr_ref}\") (unit 1))"
                );
                let _ = writeln!(out, "      )");
                let _ = writeln!(out, "    )");
                let _ = writeln!(out, "  )");
                continue;
            }
            let lu = det_uuid("term_lbl", &format!("{sheet_key}_{r_idx}_{t_idx}_{}", term.label));
            let use_hier = term.kind == "global_flag" && hier_signal_nets.contains(&route.net_id);
            let use_global =
                term.kind == "global_flag" || (multi_sheet && (route.is_power || route.is_ground));
            if use_hier {
                let (rot, justify) = match term.dir {
                    Side::West => (180, "right"),
                    Side::East => (0, "left"),
                    Side::North => (90, "left"),
                    Side::South => (270, "right"),
                };
                let _ = writeln!(
                    out,
                    "  (hierarchical_label \"{}\" (shape bidirectional) (at {:.2} {:.2} {rot}) (fields_autoplaced yes) (effects (font (size 1.27 1.27)) (justify {justify})) (uuid \"{lu}\"))",
                    escape_sexpr(&term.label),
                    term.pos.x,
                    term.pos.y
                );
            } else if use_global {
                let (rot, justify) = match term.dir {
                    Side::West => (180, "right"),
                    Side::East => (0, "left"),
                    Side::North => (90, "left"),
                    Side::South => (270, "right"),
                };
                let _ = writeln!(
                    out,
                    "  (global_label \"{}\" (shape bidirectional) (at {:.2} {:.2} {rot}) (fields_autoplaced yes) (effects (font (size 1.27 1.27)) (justify {justify})) (uuid \"{lu}\"))",
                    escape_sexpr(&term.label),
                    term.pos.x,
                    term.pos.y
                );
            } else {
                let (rot, justify) = match term.dir {
                    Side::West => (0, "right bottom"),
                    Side::East => (0, "left bottom"),
                    Side::North => (0, "left bottom"),
                    Side::South => (0, "left top"),
                };
                let _ = writeln!(
                    out,
                    "  (label \"{}\" (at {:.2} {:.2} {rot}) (effects (font (size 1.27 1.27)) (justify {justify})) (uuid \"{lu}\"))",
                    escape_sexpr(&term.label),
                    term.pos.x,
                    term.pos.y
                );
            }
        }
    }

    // 3b. Auto-attach official `power:PWR_FLAG` symbols onto power/ground rails without a KiCad `power_out` driver
    if has_pwr_flag_lib {
        let mut flg_idx = 0usize;
        let mut flagged_nets: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for route in &sheet_routes {
            if !nets_needing_pwr_flag.contains(&route.net_id)
                || flagged_nets.contains(&route.net_id)
            {
                continue;
            }
            let anchor = route
                .terminals
                .first()
                .map(|t| t.pos)
                .or_else(|| route.segments.first().map(|s| s.p0));
            let Some(pt) = anchor else {
                continue;
            };
            flagged_nets.insert(route.net_id.clone());
            flg_idx += 1;
            let flg_ref = format!("#FLG{page_num:02}{flg_idx:03}");
            let fu = det_uuid("pwr_flg", &format!("{sheet_key}_{}", route.net_id));
            let pin_u = det_uuid("pwr_flg_pin", &format!("{sheet_key}_{}", route.net_id));
            let _ = writeln!(out, "  (symbol");
            let _ = writeln!(out, "    (lib_id \"power:PWR_FLAG\")");
            let _ = writeln!(out, "    (at {:.2} {:.2} 0)", pt.x, pt.y);
            let _ = writeln!(out, "    (unit 1)");
            let _ = writeln!(out, "    (exclude_from_sim no)");
            let _ = writeln!(out, "    (in_bom no)");
            let _ = writeln!(out, "    (on_board no)");
            let _ = writeln!(out, "    (dnp no)");
            let _ = writeln!(out, "    (uuid \"{fu}\")");
            let _ = writeln!(
                out,
                "    (property \"Reference\" \"{flg_ref}\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                pt.x, pt.y + 2.54
            );
            let _ = writeln!(
                out,
                "    (property \"Value\" \"PWR_FLAG\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                pt.x, pt.y - 2.54
            );
            let _ = writeln!(
                out,
                "    (property \"Footprint\" \"\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                pt.x, pt.y
            );
            let _ = writeln!(
                out,
                "    (property \"Datasheet\" \"\" (at {:.2} {:.2} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                pt.x, pt.y
            );
            let _ = writeln!(out, "    (pin \"1\" (uuid \"{pin_u}\"))");
            let _ = writeln!(out, "    (instances");
            let _ = writeln!(out, "      (project \"{}\"", escape_sexpr(&ir.project.name));
            let _ = writeln!(
                out,
                "        (path \"{inst_path}\" (reference \"{flg_ref}\") (unit 1))"
            );
            let _ = writeln!(out, "      )");
            let _ = writeln!(out, "    )");
            let _ = writeln!(out, "  )");
        }
    }

    let _ = writeln!(out, "  (sheet_instances");
    let _ = writeln!(out, "    (path \"/\" (page \"{page_num}\"))");
    let _ = writeln!(out, "  )");
    let _ = writeln!(out, ")");
    out
}

/// Export an Option-A `ExplicitSchematicSheetIr` directly to a lossless KiCad 9 `.kicad_sch` file.
fn export_explicit_kicad_sheet(
    ir: &CanonicalIr,
    es: &ExplicitSchematicSheetIr,
    inst_paths: &[(String, String)], // (semantic_path, kicad_uuid_path)
    page_num: usize,
) -> String {
    let mut out = String::new();
    let root_uuid = det_uuid("root", &es.sheet_id);
    let fallback_paths = vec![("/".to_string(), format!("/{root_uuid}"))];
    let active_paths = if inst_paths.is_empty() {
        fallback_paths.as_slice()
    } else {
        inst_paths
    };

    // Format KiCad paper spec (e.g. "A3 portrait" -> `(paper "A3" portrait)`, "A4 landscape" -> `(paper "A4")`)
    let paper_parts: Vec<&str> = es.paper.split_whitespace().collect();
    let paper_size = paper_parts.first().copied().unwrap_or("A4");
    let paper_portrait = paper_parts.iter().any(|p| p.eq_ignore_ascii_case("portrait"));

    let _ = writeln!(out, "(kicad_sch");
    let _ = writeln!(out, "  (version 20250114)");
    let _ = writeln!(out, "  (generator \"edl\")");
    let _ = writeln!(out, "  (generator_version \"2.1.0\")");
    let _ = writeln!(out, "  (uuid \"{root_uuid}\")");
    if paper_portrait {
        let _ = writeln!(out, "  (paper \"{}\" portrait)", escape_sexpr(paper_size));
    } else {
        let _ = writeln!(out, "  (paper \"{}\")", escape_sexpr(paper_size));
    }
    let _ = writeln!(out, "  (title_block");
    let _ = writeln!(
        out,
        "    (title \"{}\")",
        escape_sexpr(es.title.as_deref().unwrap_or(&ir.project.name))
    );
    if let Some(ref rev) = es.rev {
        let _ = writeln!(out, "    (rev \"{}\")", escape_sexpr(rev));
    }
    if let Some(ref auth) = es.author {
        let _ = writeln!(out, "    (company \"{}\")", escape_sexpr(auth));
    }
    let _ = writeln!(out, "    (comment 1 \"Generated by EDL v2.1.0\")");
    let _ = writeln!(out, "  )");

    // 1. Verbatim embedded `(lib_symbols ...)`
    let _ = writeln!(out, "  (lib_symbols");
    for raw in es.raw_lib_symbols.values() {
        for line in raw.lines() {
            let _ = writeln!(out, "    {line}");
        }
    }
    let _ = writeln!(out, "  )");

    // 1b. Named bus aliases (`(bus_alias "DDR4" (members ...))`)
    for (bname, members) in &es.bus_aliases {
        let mem_s = members
            .iter()
            .map(|m| format!("\"{}\"", escape_sexpr(m)))
            .collect::<Vec<_>>()
            .join(" ");
        let _ = writeln!(
            out,
            "  (bus_alias \"{}\" (members {mem_s}))",
            escape_sexpr(bname)
        );
    }

    // 2. Non-electrical graphics (lines / rectangles) and wrapped comment text boxes
    let fmt_stroke = |stype: Option<&str>, width: Option<f64>, color: Option<&str>| -> String {
        let w = width.unwrap_or(0.0);
        let t = stype.unwrap_or("default");
        let mut s = format!("(stroke (width {w:.4}) (type {t})");
        if let Some(c) = color {
            let _ = write!(s, " (color {c})");
        }
        s.push(')');
        s
    };
    let fmt_fill = |color: Option<&str>| -> String {
        if let Some(c) = color {
            format!("(fill (type color) (color {c}))")
        } else {
            "(fill (type none))".to_string()
        }
    };
    let fmt_effects = |font_size: Option<f64>, justify: Option<&str>, hide: bool| -> String {
        let sz = font_size.unwrap_or(1.27);
        let mut s = format!("(effects (font (size {sz:.4} {sz:.4}))");
        if let Some(j) = justify {
            let _ = write!(s, " (justify {j})");
        }
        if hide {
            s.push_str(" (hide yes)");
        }
        s.push(')');
        s
    };

    for (gi, gr) in es.graphics.iter().enumerate() {
        let gu = det_uuid("exp_gr", &format!("{}_{gi}", es.sheet_id));
        let st = fmt_stroke(gr.stroke_type.as_deref(), gr.stroke_width, gr.stroke_color.as_deref());
        let fl = fmt_fill(gr.fill_color.as_deref());
        if gr.kind == "rectangle" && gr.pts.len() >= 2 {
            let _ = writeln!(
                out,
                "  (rectangle (start {:.4} {:.4}) (end {:.4} {:.4}) {st} {fl} (uuid \"{gu}\"))",
                gr.pts[0].x, gr.pts[0].y, gr.pts[1].x, gr.pts[1].y
            );
        } else if gr.pts.len() >= 2 {
            let pts_s = gr
                .pts
                .iter()
                .map(|p| format!("(xy {:.4} {:.4})", p.x, p.y))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                out,
                "  (polyline (pts {pts_s}) {st} {fl} (uuid \"{gu}\"))"
            );
        }
    }
    for (tbi, tb) in es.text_boxes.iter().enumerate() {
        let tbu = det_uuid("exp_tb", &format!("{}_{tbi}", es.sheet_id));
        let st = fmt_stroke(tb.stroke_type.as_deref(), tb.stroke_width, tb.stroke_color.as_deref());
        let fl = fmt_fill(tb.fill_color.as_deref());
        let eff = fmt_effects(tb.font_size, tb.justify.as_deref(), false);
        let _ = writeln!(
            out,
            "  (text_box \"{}\" (exclude_from_sim no) (at {:.4} {:.4} {}) (size {:.4} {:.4}) (margins 0.9525 0.9525 0.9525 0.9525) {st} {fl} {eff} (uuid \"{tbu}\"))",
            escape_sexpr(&tb.text),
            tb.x,
            tb.y,
            tb.orient_deg,
            tb.w,
            tb.h
        );
    }

    // 3. Wires, buses, bus entries, junctions, no-connects
    for (wi, seg) in es.wires.iter().enumerate() {
        let wu = det_uuid("exp_wire", &format!("{}_{wi}", es.sheet_id));
        let _ = writeln!(
            out,
            "  (wire (pts (xy {:.4} {:.4}) (xy {:.4} {:.4})) (stroke (width 0) (type default)) (uuid \"{wu}\"))",
            seg.p0.x, seg.p0.y, seg.p1.x, seg.p1.y
        );
    }
    for (bi, seg) in es.buses.iter().enumerate() {
        let bu = det_uuid("exp_bus", &format!("{}_{bi}", es.sheet_id));
        let _ = writeln!(
            out,
            "  (bus (pts (xy {:.4} {:.4}) (xy {:.4} {:.4})) (stroke (width 0) (type default)) (uuid \"{bu}\"))",
            seg.p0.x, seg.p0.y, seg.p1.x, seg.p1.y
        );
    }
    for (bei, be) in es.bus_entries.iter().enumerate() {
        let beu = det_uuid("exp_be", &format!("{}_{bei}", es.sheet_id));
        let _ = writeln!(
            out,
            "  (bus_entry (at {:.4} {:.4}) (size {:.4} {:.4}) (stroke (width 0) (type default)) (uuid \"{beu}\"))",
            be.x, be.y, be.dx, be.dy
        );
    }
    for (ji, pt) in es.junctions.iter().enumerate() {
        let ju = det_uuid("exp_junc", &format!("{}_{ji}", es.sheet_id));
        let _ = writeln!(
            out,
            "  (junction (at {:.4} {:.4}) (diameter 0) (color 0 0 0 0) (uuid \"{ju}\"))",
            pt.x, pt.y
        );
    }
    for (ni, pt) in es.no_connects.iter().enumerate() {
        let nu = det_uuid("exp_nc", &format!("{}_{ni}", es.sheet_id));
        let _ = writeln!(
            out,
            "  (no_connect (at {:.4} {:.4}) (uuid \"{nu}\"))",
            pt.x, pt.y
        );
    }

    // 4. Labels (local, global, hierarchical, text)
    for (li, lb) in es.labels.iter().enumerate() {
        let lu = det_uuid("exp_lbl", &format!("{}_{li}_{}", es.sheet_id, lb.text));
        let eff = fmt_effects(lb.font_size, lb.justify.as_deref(), false);
        match lb.kind.as_str() {
            "global_label" => {
                let sh = lb.shape.as_deref().unwrap_or("bidirectional");
                let _ = writeln!(
                    out,
                    "  (global_label \"{}\" (shape {sh}) (at {:.4} {:.4} {}) (fields_autoplaced yes) {eff} (uuid \"{lu}\"))",
                    escape_sexpr(&lb.text),
                    lb.x,
                    lb.y,
                    lb.orient_deg
                );
            }
            "hierarchical_label" => {
                let sh = lb.shape.as_deref().unwrap_or("bidirectional");
                let _ = writeln!(
                    out,
                    "  (hierarchical_label \"{}\" (shape {sh}) (at {:.4} {:.4} {}) (fields_autoplaced yes) {eff} (uuid \"{lu}\"))",
                    escape_sexpr(&lb.text),
                    lb.x,
                    lb.y,
                    lb.orient_deg
                );
            }
            "text" => {
                let _ = writeln!(
                    out,
                    "  (text \"{}\" (exclude_from_sim no) (at {:.4} {:.4} {}) {eff} (uuid \"{lu}\"))",
                    escape_sexpr(&lb.text),
                    lb.x,
                    lb.y,
                    lb.orient_deg
                );
            }
            _ => {
                let _ = writeln!(
                    out,
                    "  (label \"{}\" (at {:.4} {:.4} {}) (fields_autoplaced yes) {eff} (uuid \"{lu}\"))",
                    escape_sexpr(&lb.text),
                    lb.x,
                    lb.y,
                    lb.orient_deg
                );
            }
        }
    }

    // 5. Placed component symbol instances (preserving exact coordinates, rotation, mirror, unit, props & field styling!)
    for (si, sym) in es.symbols.iter().enumerate() {
        let su = det_uuid("exp_sym", &format!("{}_{}_{}_{si}", es.sheet_id, sym.ref_id, sym.unit));
        let _ = writeln!(out, "  (symbol");
        let _ = writeln!(out, "    (lib_id \"{}\")", escape_sexpr(&sym.lib_id));
        let _ = writeln!(out, "    (at {:.4} {:.4} {})", sym.x, sym.y, sym.orient_deg);
        if let Some(ref mir) = sym.mirror {
            let _ = writeln!(out, "    (mirror {mir})");
        }
        let _ = writeln!(out, "    (unit {})", sym.unit);
        let _ = writeln!(out, "    (exclude_from_sim no)");
        let _ = writeln!(out, "    (in_bom {})", if sym.in_bom { "yes" } else { "no" });
        let _ = writeln!(out, "    (on_board {})", if sym.on_board { "yes" } else { "no" });
        let _ = writeln!(out, "    (dnp {})", if sym.dnp { "yes" } else { "no" });
        let _ = writeln!(out, "    (fields_autoplaced yes)");
        let _ = writeln!(out, "    (uuid \"{su}\")");

        let find_field = |fname: &str| sym.fields.iter().find(|f| f.name == fname);

        // Reference
        let (rx, ry, rrot) = sym
            .ref_at
            .map(|a| (a[0], a[1], a[2].round() as i32))
            .unwrap_or((sym.x, sym.y - 2.54, 0));
        if let Some(f) = find_field("Reference") {
            let eff = fmt_effects(f.font_size, f.justify.as_deref(), f.hide);
            let _ = writeln!(
                out,
                "    (property \"Reference\" \"{}\" (at {:.4} {:.4} {}) {eff})",
                escape_sexpr(&sym.ref_id),
                f.x,
                f.y,
                f.orient_deg
            );
        } else {
            let _ = writeln!(
                out,
                "    (property \"Reference\" \"{}\" (at {:.4} {:.4} {rrot}) (effects (font (size 1.27 1.27))))",
                escape_sexpr(&sym.ref_id),
                rx,
                ry
            );
        }

        // Value
        let (vx, vy, vrot) = sym
            .val_at
            .map(|a| (a[0], a[1], a[2].round() as i32))
            .unwrap_or((sym.x, sym.y + 2.54, 0));
        if let Some(f) = find_field("Value") {
            let eff = fmt_effects(f.font_size, f.justify.as_deref(), f.hide);
            let vtext = f.value.as_deref().unwrap_or(&sym.value);
            let _ = writeln!(
                out,
                "    (property \"Value\" \"{}\" (at {:.4} {:.4} {}) {eff})",
                escape_sexpr(vtext),
                f.x,
                f.y,
                f.orient_deg
            );
        } else {
            let _ = writeln!(
                out,
                "    (property \"Value\" \"{}\" (at {:.4} {:.4} {vrot}) (effects (font (size 1.27 1.27))))",
                escape_sexpr(&sym.value),
                vx,
                vy
            );
        }

        // Footprint
        if let Some(f) = find_field("Footprint") {
            let eff = fmt_effects(f.font_size, f.justify.as_deref(), f.hide);
            let ftext = f
                .value
                .as_deref()
                .or(sym.footprint.as_deref())
                .unwrap_or("");
            let _ = writeln!(
                out,
                "    (property \"Footprint\" \"{}\" (at {:.4} {:.4} {}) {eff})",
                escape_sexpr(ftext),
                f.x,
                f.y,
                f.orient_deg
            );
        } else {
            let _ = writeln!(
                out,
                "    (property \"Footprint\" \"{}\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                escape_sexpr(sym.footprint.as_deref().unwrap_or("")),
                sym.x,
                sym.y
            );
        }

        // Datasheet
        if let Some(f) = find_field("Datasheet") {
            let eff = fmt_effects(f.font_size, f.justify.as_deref(), f.hide);
            let dtext = f
                .value
                .as_deref()
                .or(sym.datasheet.as_deref())
                .unwrap_or("");
            let _ = writeln!(
                out,
                "    (property \"Datasheet\" \"{}\" (at {:.4} {:.4} {}) {eff})",
                escape_sexpr(dtext),
                f.x,
                f.y,
                f.orient_deg
            );
        } else {
            let _ = writeln!(
                out,
                "    (property \"Datasheet\" \"{}\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                escape_sexpr(sym.datasheet.as_deref().unwrap_or("")),
                sym.x,
                sym.y
            );
        }

        // Additional visible/styled custom fields (e.g. `Description` "±1%", `Val` "2M2") + remaining hidden props
        let mut emitted_props: BTreeSet<String> = [
            "Reference".to_string(),
            "Value".to_string(),
            "Footprint".to_string(),
            "Datasheet".to_string(),
        ]
        .into_iter()
        .collect();
        for f in &sym.fields {
            if !emitted_props.insert(f.name.clone()) {
                continue;
            }
            let val = f
                .value
                .as_deref()
                .or_else(|| {
                    sym.props
                        .iter()
                        .find(|(k, _)| k == &f.name)
                        .map(|(_, v)| v.as_str())
                })
                .unwrap_or("");
            let eff = fmt_effects(f.font_size, f.justify.as_deref(), f.hide);
            let _ = writeln!(
                out,
                "    (property \"{}\" \"{}\" (at {:.4} {:.4} {}) {eff})",
                escape_sexpr(&f.name),
                escape_sexpr(val),
                f.x,
                f.y,
                f.orient_deg
            );
        }
        for (pk, pv) in &sym.props {
            if !emitted_props.insert(pk.clone()) {
                continue;
            }
            let _ = writeln!(
                out,
                "    (property \"{}\" \"{}\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
                escape_sexpr(pk),
                escape_sexpr(pv),
                sym.x,
                sym.y
            );
        }
        let _ = writeln!(
            out,
            "    (property \"EDL_ID\" \"{}\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            escape_sexpr(&sym.ref_id),
            sym.x,
            sym.y
        );
        for pnum in &sym.pin_numbers {
            let pu = det_uuid("exp_pin", &format!("{}_{}_{}_{}", es.sheet_id, sym.ref_id, sym.unit, pnum));
            let _ = writeln!(out, "    (pin \"{}\" (uuid \"{pu}\"))", escape_sexpr(pnum));
        }
        let _ = writeln!(out, "    (instances");
        let _ = writeln!(out, "      (project \"{}\"", escape_sexpr(&ir.project.name));
        for (sem_path, uuid_path) in active_paths {
            let inst_ref = sym
                .instances
                .iter()
                .find(|(sp, _)| sp == sem_path)
                .map(|(_, r)| r.as_str())
                .unwrap_or(&sym.ref_id);
            let _ = writeln!(
                out,
                "        (path \"{uuid_path}\" (reference \"{}\") (unit {}))",
                escape_sexpr(inst_ref),
                sym.unit
            );
        }
        let _ = writeln!(out, "      )");
        let _ = writeln!(out, "    )");
        let _ = writeln!(out, "  )");
    }

    // 6. Placed power / PWR_FLAG symbol instances
    for (pi, pw) in es.powers.iter().enumerate() {
        let pu = det_uuid("exp_pwr", &format!("{}_{pi}_{}", es.sheet_id, pw.reference));
        let pin_u = det_uuid("exp_pwr_pin", &format!("{}_{pi}_{}", es.sheet_id, pw.reference));
        let _ = writeln!(out, "  (symbol");
        let _ = writeln!(out, "    (lib_id \"{}\")", escape_sexpr(&pw.lib_id));
        let _ = writeln!(out, "    (at {:.4} {:.4} {})", pw.x, pw.y, pw.orient_deg);
        if let Some(ref mir) = pw.mirror {
            let _ = writeln!(out, "    (mirror {mir})");
        }
        let _ = writeln!(out, "    (unit 1)");
        let _ = writeln!(out, "    (exclude_from_sim no)");
        let _ = writeln!(out, "    (in_bom no)");
        let _ = writeln!(out, "    (on_board no)");
        let _ = writeln!(out, "    (dnp no)");
        let _ = writeln!(out, "    (fields_autoplaced yes)");
        let _ = writeln!(out, "    (uuid \"{pu}\")");
        let _ = writeln!(
            out,
            "    (property \"Reference\" \"{}\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            escape_sexpr(&pw.reference),
            pw.x,
            pw.y
        );
        let (pvx, pvy, pvrot) = pw
            .val_at
            .map(|a| (a[0], a[1], a[2].round() as i32))
            .unwrap_or((pw.x, pw.y, 0));
        let pveff = fmt_effects(None, pw.val_justify.as_deref(), pw.val_hide);
        let _ = writeln!(
            out,
            "    (property \"Value\" \"{}\" (at {:.4} {:.4} {pvrot}) {pveff})",
            escape_sexpr(&pw.value),
            pvx,
            pvy
        );
        let _ = writeln!(
            out,
            "    (property \"Footprint\" \"\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            pw.x, pw.y
        );
        let _ = writeln!(
            out,
            "    (property \"Datasheet\" \"\" (at {:.4} {:.4} 0) (effects (font (size 1.27 1.27)) (hide yes)))",
            pw.x, pw.y
        );
        let _ = writeln!(out, "    (pin \"1\" (uuid \"{pin_u}\"))");
        let _ = writeln!(out, "    (instances");
        let _ = writeln!(out, "      (project \"{}\"", escape_sexpr(&ir.project.name));
        for (idx_p, (_sem_path, uuid_path)) in active_paths.iter().enumerate() {
            let pref = if active_paths.len() > 1 {
                format!("{}_{}", pw.reference, idx_p + 1)
            } else {
                pw.reference.clone()
            };
            let _ = writeln!(
                out,
                "        (path \"{uuid_path}\" (reference \"{}\") (unit 1))",
                escape_sexpr(&pref)
            );
        }
        let _ = writeln!(out, "      )");
        let _ = writeln!(out, "    )");
        let _ = writeln!(out, "  )");
    }

    // 7. Hierarchical sheet blocks (if any)
    for (bi, sb) in es.sheet_blocks.iter().enumerate() {
        let su = det_uuid("exp_sheet", &format!("{}_{bi}_{}", es.sheet_id, sb.name));
        let _ = writeln!(out, "  (sheet");
        let _ = writeln!(out, "    (at {:.4} {:.4})", sb.x, sb.y);
        let _ = writeln!(out, "    (size {:.4} {:.4})", sb.w, sb.h);
        let _ = writeln!(out, "    (fields_autoplaced yes)");
        let _ = writeln!(out, "    (stroke (width 0.1524) (type solid))");
        let sfill = sb.fill_color.as_deref().unwrap_or("0 0 0 0.0000");
        let _ = writeln!(out, "    (fill (color {sfill}))");
        let _ = writeln!(out, "    (uuid \"{su}\")");
        let (nx, ny, nrot) = sb
            .name_at
            .map(|a| (a[0], a[1], a[2].round() as i32))
            .unwrap_or((sb.x, sb.y - 1.27, 0));
        let (fx, fy, frot) = sb
            .file_at
            .map(|a| (a[0], a[1], a[2].round() as i32))
            .unwrap_or((sb.x, sb.y + sb.h + 1.27, 0));
        let fjust = sb.file_justify.as_deref().unwrap_or("left top");
        let _ = writeln!(
            out,
            "    (property \"Sheetname\" \"{}\" (at {:.4} {:.4} {nrot}) (effects (font (size 1.27 1.27)) (justify left bottom)))",
            escape_sexpr(&sb.name),
            nx,
            ny
        );
        let _ = writeln!(
            out,
            "    (property \"Sheetfile\" \"{}\" (at {:.4} {:.4} {frot}) (effects (font (size 1.27 1.27)) (justify {fjust})))",
            escape_sexpr(&sb.file),
            fx,
            fy
        );
        for (pi, sp) in sb.pins.iter().enumerate() {
            let spu = det_uuid("exp_spin", &format!("{}_{bi}_{pi}_{}", es.sheet_id, sp.name));
            let peff = fmt_effects(None, sp.justify.as_deref(), false);
            let _ = writeln!(
                out,
                "    (pin \"{}\" {} (at {:.4} {:.4} {}) {peff} (uuid \"{spu}\"))",
                escape_sexpr(&sp.name),
                sp.shape,
                sp.x,
                sp.y,
                sp.orient_deg
            );
        }
        let _ = writeln!(out, "  )");
    }

    let _ = writeln!(out, "  (sheet_instances");
    let _ = writeln!(out, "    (path \"/\" (page \"{page_num}\"))");
    let _ = writeln!(out, "  )");
    let _ = writeln!(out, ")");
    out
}

fn kicad_pin_etype(role: PinRole, is_power_driver: bool) -> &'static str {
    if is_power_driver {
        return "power_out";
    }
    match role {
        PinRole::PowerOut => "power_out",
        PinRole::PowerIn => "power_in",
        PinRole::Ground => "power_in",
        PinRole::Input => "input",
        PinRole::Output => "output",
        PinRole::Bidir => "bidirectional",
        PinRole::Passive => "passive",
        PinRole::Nc => "no_connect",
    }
}

fn snap254(v: f64) -> f64 {
    (v / 2.54).round() * 2.54
}

fn prefix_of(id: &str) -> String {
    let p: String = id.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if p.is_empty() {
        "U".to_string()
    } else {
        p
    }
}

fn escape_sexpr(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
        .replace('\r', "")
}

/// Simple deterministic FNV-1a-based UUIDv4-formatted identifier for reproducible KiCad output.
fn det_uuid(kind: &str, key: &str) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4;
    for b in kind.bytes().chain([b':']).chain(key.bytes()) {
        h1 ^= b as u64;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 ^= (b as u64).wrapping_add(0x55);
        h2 = h2.wrapping_mul(0x100000001b3);
    }
    format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (h1 >> 32) as u32,
        ((h1 >> 16) & 0xffff) as u16,
        (h1 & 0x0fff) as u16,
        ((h2 >> 48) & 0x0fff) as u16,
        h2 & 0x0000_ffff_ffff_ffff
    )
}
