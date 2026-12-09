use edl::core::impact::analyze_impact;
use edl::core::ir::VerificationStatus;
use edl::core::span::Severity;
use edl::{compile_file_profiled, compile_source};
use std::path::Path;

#[test]
fn declarative_constraints_verify_and_catch_mandatory_and_strong_violations_on_civil_and_sld() {
    let base_civil = std::fs::read_to_string("examples/substation_site_civil.edl").unwrap();

    let passing_src = base_civil.replacen(
        "  }\n}",
        r#"  }
  constraint SiteSpec_StormSlope: mandatory {
    standard: "BS EN 752 / Site Civil Spec"
    description: "Site stormwater slope must be >= 0.60%"
    target_kind: "civil.drain_pipe"
    property: "slope_pct"
    op: ">="
    value: 0.60
  }
  constraint SiteSpec_DuctFill: strong {
    standard: "IEC 60364 / Site Civil Spec"
    target: "MV_11KV_Feeder"
    property: "duct_fill_pct"
    op: "<="
    value: 35.0
  }
}"#,
        1,
    );
    let ir_ok = compile_source("site_pass.edl", &passing_src).unwrap();
    assert!(!ir_ok.project.has_errors, "unexpected errors: {:?}", ir_ok.diagnostics);
    for cid in ["USR_SiteSpec_StormSlope", "USR_SiteSpec_DuctFill"] {
        let ev = ir_ok
            .evidence
            .iter()
            .find(|e| e.check_id == cid)
            .unwrap_or_else(|| panic!("missing evidence {cid}"));
        assert_eq!(ev.status, VerificationStatus::ExactlyChecked);
    }

    let failing_src = passing_src
        .replace("value: 0.60", "value: 0.80")
        .replace("value: 35.0", "value: 20.0");
    let ir_bad = compile_source("site_fail.edl", &failing_src).unwrap();
    assert!(ir_bad.project.has_errors);
    assert!(ir_bad
        .diagnostics
        .iter()
        .any(|d| d.code == "E_CONSTRAINT_VIOLATED" && d.severity == Severity::Error));
    assert!(ir_bad
        .diagnostics
        .iter()
        .any(|d| d.code == "W_CONSTRAINT_STRONG" && d.severity == Severity::Warning));

    let base_sld = std::fs::read_to_string("examples/building_power_sld_2x1600kva.edl").unwrap();
    let sld_with_strict_vd = format!(
        "{}\n  constraint StrictLoadVD: mandatory {{\n    standard: \"Hospital Critical Power Spec\"\n    target_kind: \"sld.load\"\n    property: \"du_total_pct\"\n    op: \"<=\"\n    value: 0.1\n  }}\n}}",
        base_sld.trim_end().trim_end_matches('}')
    );
    let ir_sld = compile_source("sld_strict_vd.edl", &sld_with_strict_vd).unwrap();
    assert!(ir_sld.project.has_errors);
    assert!(ir_sld.diagnostics.iter().any(|d| d.code == "E_CONSTRAINT_VIOLATED"));
}

#[test]
fn impact_analysis_traverses_real_civil_sld_and_arch_dependency_graphs() {
    let civil_ir = compile_source(
        "examples/substation_site_civil.edl",
        &std::fs::read_to_string("examples/substation_site_civil.edl").unwrap(),
    )
    .unwrap();
    let rep_mh = analyze_impact(&civil_ir, "MH_SW01");
    assert!(rep_mh.target_found);
    assert!(rep_mh.direct_impacts.contains(&"StormMain_01".to_string()));
    assert!(rep_mh.cascading_impacts.contains(&"MH_SW02".to_string()));
    assert!(rep_mh.cascading_impacts.contains(&"MV_11KV_Feeder".to_string()));
    assert!(rep_mh
        .affected_checks
        .contains(&"C5_drainage_invert_slope_and_cover".to_string()));

    let sld_ir = compile_source(
        "examples/building_power_sld_2x1600kva.edl",
        &std::fs::read_to_string("examples/building_power_sld_2x1600kva.edl").unwrap(),
    )
    .unwrap();
    let rep_tx = analyze_impact(&sld_ir, "T1");
    assert!(rep_tx.target_found);
    assert_eq!(rep_tx.target_kind.as_deref(), Some("sld.source"));
    assert!(rep_tx.direct_impacts.contains(&"LVMD_A".to_string()));
    assert!(!rep_tx.cascading_impacts.is_empty());
    assert_eq!(rep_tx.risk_level, "high");
}

#[test]
fn compile_file_profiled_reports_non_negative_stage_timings() {
    let (ir, prof) = compile_file_profiled(Path::new("examples/substation_site_civil.edl")).unwrap();
    assert!(!ir.project.has_errors);
    assert!(prof.total_ms >= 0.0);
    assert!(prof.total_ms >= prof.parse_ms);
    assert!(prof.total_ms < 5000.0);
}
