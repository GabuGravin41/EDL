//! Pre-Edit Blast-Radius & Impact Analyzer (`edl impact` / MCP `edl_impact`) — v3.8.0.
//!
//! Given a solved [`CanonicalIr`] and a target entity ID or net name, traverses the real dependency graph
//! across `elec`, `elec.sld`, `civil`, `arch`, `mep.elec`, and `mep.plumbing` to report:
//! - Direct 1-hop dependents (connected nets, hosted devices, paired rails, attached drain pipes, downstream buses)
//! - Cascading 2+-hop downstream impacts
//! - Verification evidence checks (`ir.evidence`) whose subjects include the target or any impacted entity
//! - Risk classification (`low` | `medium` | `high`)

use crate::core::ir::{CanonicalIr, EntityGeometryIr};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactReport {
    pub project: String,
    pub domain: String,
    pub target: String,
    pub target_found: bool,
    pub target_kind: Option<String>,
    pub direct_impacts: Vec<String>,
    pub cascading_impacts: Vec<String>,
    pub affected_checks: Vec<String>,
    pub risk_level: String,
    pub summary: String,
}

fn add_edge(adj: &mut BTreeMap<String, BTreeSet<String>>, a: &str, b: &str) {
    if a.is_empty() || b.is_empty() || a == b {
        return;
    }
    adj.entry(a.to_string()).or_default().insert(b.to_string());
}

fn add_undirected(adj: &mut BTreeMap<String, BTreeSet<String>>, a: &str, b: &str) {
    add_edge(adj, a, b);
    add_edge(adj, b, a);
}

/// Analyze the real solved Canonical IR dependency graph around `target`.
pub fn analyze_impact(ir: &CanonicalIr, target: &str) -> ImpactReport {
    let mut directed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut kinds: BTreeMap<String, String> = BTreeMap::new();

    // 1. Index all top-level entities and domain-specific structural relations
    for e in &ir.entities {
        kinds.insert(e.id.clone(), e.kind.clone());

        // Civil dependencies: track_rail gauge_pair, drain_pipe <-> manholes, boundary_edge <-> track_rails
        if e.kind == "civil.track_rail" {
            if let Some(gp) = e.props.get("gauge_pair").and_then(|v| v.as_str()) {
                add_undirected(&mut directed, &e.id, gp);
            }
            for q in ir.entities.iter().filter(|x| x.kind == "civil.boundary_edge") {
                add_edge(&mut directed, &q.id, &e.id);
            }
        } else if e.kind == "civil.drain_pipe" {
            if let Some(fp) = e.props.get("from_pit").and_then(|v| v.as_str()) {
                add_undirected(&mut directed, fp, &e.id);
            }
            if let Some(tp) = e.props.get("to_pit").and_then(|v| v.as_str()) {
                add_undirected(&mut directed, tp, &e.id);
            }
            // Trench separation checks couple cable trenches with drain pipes
            for tr in ir.entities.iter().filter(|x| x.kind == "civil.cable_trench") {
                add_undirected(&mut directed, &e.id, &tr.id);
            }
        }

        // Arch & MEP hosting dependencies (room -> doors/windows/fixtures/mep devices, circuit -> devices)
        if let Some(room) = e.props.get("room").and_then(|v| v.as_str()) {
            add_edge(&mut directed, room, &e.id);
        }
        if let Some(hw) = e.props.get("host_wall").and_then(|v| v.as_str()) {
            if let Some(rest) = hw.strip_prefix("W_Shared_") {
                for part in rest.split('_') {
                    if kinds.contains_key(part) || ir.entities.iter().any(|x| x.id == part) {
                        add_edge(&mut directed, part, &e.id);
                    }
                }
            } else if let Some(rest) = hw.strip_prefix("W_Ext_") {
                if let Some(r) = rest.split('_').next() {
                    add_edge(&mut directed, r, &e.id);
                }
            }
        }
        if let EntityGeometryIr::MepDevice { room, circuit, .. } = &e.geometry {
            add_edge(&mut directed, room, &e.id);
            if let Some(c) = circuit {
                add_edge(&mut directed, c, &e.id);
            }
        }

        // Power SLD directed power flow tree: source -> bus -> coupler/feeder -> downstream bus -> loads
        if e.kind == "sld.model" {
            if let EntityGeometryIr::Custom { data, .. } = &e.geometry {
                if let Some(srcs) = data.get("sources").and_then(|v| v.as_array()) {
                    for s in srcs {
                        if let (Some(id), Some(bus)) = (
                            s.get("id").and_then(|v| v.as_str()),
                            s.get("bus").and_then(|v| v.as_str()),
                        ) {
                            kinds.insert(id.to_string(), "sld.source".into());
                            add_edge(&mut directed, id, bus);
                        }
                    }
                }
                if let Some(buses) = data.get("buses").and_then(|v| v.as_array()) {
                    for b in buses {
                        if let Some(id) = b.get("id").and_then(|v| v.as_str()) {
                            kinds.insert(id.to_string(), "sld.bus".into());
                        }
                    }
                }
                if let Some(cps) = data.get("couplers").and_then(|v| v.as_array()) {
                    for c in cps {
                        if let (Some(id), Some(a), Some(b)) = (
                            c.get("id").and_then(|v| v.as_str()),
                            c.get("bus_a").and_then(|v| v.as_str()),
                            c.get("bus_b").and_then(|v| v.as_str()),
                        ) {
                            kinds.insert(id.to_string(), "sld.coupler".into());
                            add_undirected(&mut directed, a, id);
                            add_undirected(&mut directed, id, b);
                        }
                    }
                }
                if let Some(fdrs) = data.get("feeders").and_then(|v| v.as_array()) {
                    for f in fdrs {
                        if let (Some(id), Some(fb), Some(tb)) = (
                            f.get("id").and_then(|v| v.as_str()),
                            f.get("from_bus").and_then(|v| v.as_str()),
                            f.get("to_bus").and_then(|v| v.as_str()),
                        ) {
                            kinds.insert(id.to_string(), "sld.feeder".into());
                            add_edge(&mut directed, fb, id);
                            add_edge(&mut directed, id, tb);
                        }
                    }
                }
                if let Some(lds) = data.get("loads").and_then(|v| v.as_array()) {
                    for l in lds {
                        if let (Some(id), Some(bus)) = (
                            l.get("id").and_then(|v| v.as_str()),
                            l.get("bus").and_then(|v| v.as_str()),
                        ) {
                            kinds.insert(id.to_string(), "sld.load".into());
                            add_edge(&mut directed, bus, id);
                        }
                    }
                }
            }
        }
    }

    // 2. Index MEP electrical circuits (panel -> circuit)
    for c in &ir.mep_circuits {
        kinds.insert(c.id.clone(), "mep.circuit".into());
        add_edge(&mut directed, &c.panel_id, &c.id);
    }

    // 3. Index functional relations (electronics nets, civil drain runs, etc.)
    for rel in &ir.relations {
        kinds.insert(rel.id.clone(), rel.kind.clone());
        for ep in &rel.connects {
            let comp = ep.split('.').next().unwrap_or(ep);
            add_undirected(&mut directed, &rel.id, comp);
        }
    }

    let target_found = kinds.contains_key(target) || directed.contains_key(target);
    let target_kind = kinds.get(target).cloned();

    // BFS up to depth 3 to separate direct (depth 1) vs cascading (depth >= 2)
    let mut direct: BTreeSet<String> = BTreeSet::new();
    let mut cascading: BTreeSet<String> = BTreeSet::new();
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut q: VecDeque<(String, usize)> = VecDeque::new();
    visited.insert(target.to_string());
    q.push_back((target.to_string(), 0));

    while let Some((node, depth)) = q.pop_front() {
        if depth >= 3 {
            continue;
        }
        if let Some(neighbors) = directed.get(&node) {
            for nb in neighbors {
                if visited.insert(nb.clone()) {
                    if depth == 0 {
                        direct.insert(nb.clone());
                    } else {
                        cascading.insert(nb.clone());
                    }
                    q.push_back((nb.clone(), depth + 1));
                }
            }
        }
    }

    let mut impacted_all: BTreeSet<String> = BTreeSet::new();
    impacted_all.insert(target.to_string());
    impacted_all.extend(direct.iter().cloned());
    impacted_all.extend(cascading.iter().cloned());

    let affected_checks: Vec<String> = ir
        .evidence
        .iter()
        .filter(|ev| ev.subjects.iter().any(|s| impacted_all.contains(s)))
        .map(|ev| ev.check_id.clone())
        .collect();

    let total_impacted = direct.len() + cascading.len();
    let risk_level = if !target_found {
        "unknown"
    } else if total_impacted >= 5 || affected_checks.len() >= 4 {
        "high"
    } else if total_impacted >= 2 || affected_checks.len() >= 2 {
        "medium"
    } else {
        "low"
    }
    .to_string();

    let summary = if !target_found {
        format!("Target '{target}' was not found in project '{}'.", ir.project.name)
    } else {
        format!(
            "Editing '{}' ({}) directly impacts {} entity/entities, cascades to {} downstream item(s), and triggers {} verification proof(s) [risk: {}].",
            target,
            target_kind.as_deref().unwrap_or("entity"),
            direct.len(),
            cascading.len(),
            affected_checks.len(),
            risk_level.to_uppercase()
        )
    };

    ImpactReport {
        project: ir.project.name.clone(),
        domain: ir.project.domain.clone(),
        target: target.to_string(),
        target_found,
        target_kind,
        direct_impacts: direct.into_iter().collect(),
        cascading_impacts: cascading.into_iter().collect(),
        affected_checks,
        risk_level,
        summary,
    }
}

pub fn format_impact_text(rep: &ImpactReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "=== EDL IMPACT ANALYSIS: {} ===", rep.target);
    let _ = writeln!(out, "{}", rep.summary);
    if !rep.direct_impacts.is_empty() {
        let _ = writeln!(out, "  Direct (1-hop):    {}", rep.direct_impacts.join(", "));
    }
    if !rep.cascading_impacts.is_empty() {
        let _ = writeln!(out, "  Cascading (2+hop): {}", rep.cascading_impacts.join(", "));
    }
    if !rep.affected_checks.is_empty() {
        let _ = writeln!(out, "  Proofs Affected:   {}", rep.affected_checks.join(", "));
    }
    out
}
