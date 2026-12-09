//! Built-in 2D Site Civil & Industrial Infrastructure Domain (`civil`) — v3.7.0.
//!
//! Models and deterministically verifies 2D site civil works, industrial track/alignment geometry,
//! underground MV/LV cable trenches & duct banks, gravity drainage/stormwater networks,
//! and switchgear/equipment clearance envelopes:
//! - `C1_track_gauge_and_parallelism`: Paired rail/track parallelism & gauge within tolerance
//! - `C2_boundary_setback_clearance`: Perimeter/boundary setback & buffer margins
//! - `C3_cable_trench_bend_and_duct_fill`: MV/LV cable burial depth, duct fill limit, turn geometry
//! - `C4_utility_clash_separation`: Exact 2D separation between power trenches and drainage pipes
//! - `C5_drainage_invert_slope_and_cover`: Positive fall, self-cleansing slope >= min, ground cover
//! - `C6_equipment_clearance_zones`: Switchgear front maintenance space & encroachment checks

pub mod compile;
pub mod render;

use crate::core::ir::CanonicalIr;
use crate::domains::registry::{DomainEngine, DomainRole, ExportFormat, RuleInfo};
use crate::syntax::ast::ProjectAst;

pub struct CivilDomain;

impl DomainEngine for CivilDomain {
    fn id(&self) -> &'static str {
        "civil"
    }
    fn description(&self) -> &'static str {
        "2D site civil & industrial infrastructure: site setbacks, track alignment, MV/LV cable trenches & duct fill, drainage invert slopes & utility clash separation"
    }
    fn role(&self) -> DomainRole {
        DomainRole::Base
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["civil_works"]
    }
    fn activates(&self, ast: &ProjectAst) -> bool {
        ast.extensions.iter().any(|b| b.keyword == "civil_works")
    }
    fn compile(&self, ast: &ProjectAst, _ir: Option<CanonicalIr>) -> CanonicalIr {
        compile::compile_civil_works(ast)
    }
    fn render_svg(&self, ir: &CanonicalIr, _annotated: bool) -> Option<String> {
        (ir.project.domain == "civil").then(|| render::render_civil_svg(ir))
    }
    fn exports(&self) -> Vec<ExportFormat> {
        vec![ExportFormat {
            name: "dxf",
            extension: "dxf",
            description: "Layered AutoCAD R12 DXF with C-BOUNDARY, C-TRACK, C-TRENCH, C-DRAIN, C-MANHOLE, C-CLEARANCE, C-TEXT",
        }]
    }
    fn export(&self, format: &str, ir: &CanonicalIr) -> Option<String> {
        (format == "dxf" && ir.project.domain == "civil").then(|| render::export_civil_dxf(ir))
    }
    fn rules(&self) -> Vec<RuleInfo> {
        vec![
            RuleInfo {
                id: "C1_track_gauge_and_parallelism",
                description: "Paired industrial tracks/rails are parallel and match target gauge within tolerance",
            },
            RuleInfo {
                id: "C2_boundary_setback_clearance",
                description: "Site alignments maintain minimum setback from perimeter boundary edges",
            },
            RuleInfo {
                id: "C3_cable_trench_bend_and_duct_fill",
                description: "Cable trenches satisfy burial depth, duct fill limit, and bend geometry",
            },
            RuleInfo {
                id: "C4_utility_clash_separation",
                description: "Underground power cable trenches maintain minimum separation from drainage pipes",
            },
            RuleInfo {
                id: "C5_drainage_invert_slope_and_cover",
                description: "Gravity drainage pipes satisfy positive fall, minimum self-cleansing slope, and cover",
            },
            RuleInfo {
                id: "C6_equipment_clearance_zones",
                description: "Switchgear and equipment clearance zones meet minimum dimensions with zero encroachment",
            },
        ]
    }
}
