use edl::core::dxf_ingest::{
    inspect_dxf_doc, lift_dxf_project, parse_dxf_document, patch_dxf_from_ir, DxfGeom,
    DxfMappingProfile,
};
use edl::core::ir::VerificationStatus;
use edl::{compile_source, export_dxf, render_svg};
use std::fs;

fn sample_substation_civil_dxf_with_defects() -> String {
    // AutoCAD R2000 ASCII DXF (units = mm) with explicit handles (code 5),
    // title block, site boundary, track rails, 11kV cable trench, stormwater drainage & manholes.
    // Contains 3 deliberate engineering defects:
    //   1. South track at Y=2400mm (< 3000mm min boundary setback -> C2)
    //   2. MV 11kV trench at Y=42050mm (0.45m from storm pipe at Y=42500mm < 1.0m -> C4)
    //   3. MH_02 invert at 1.650m over 80m run from MH_01 1.850m (0.25% slope < 0.50% -> C5)
    r#"0
SECTION
2
HEADER
9
$ACADVER
1
AC1015
9
$INSUNITS
70
4
0
ENDSEC
0
SECTION
2
TABLES
0
TABLE
2
LAYER
70
7
0
LAYER
2
C-TITLE
70
0
62
7
6
CONTINUOUS
0
LAYER
2
C-BOUNDARY
70
0
62
4
6
CONTINUOUS
0
LAYER
2
C-TRACK
70
0
62
7
6
CONTINUOUS
0
LAYER
2
C-TRENCH-11KV
70
0
62
1
6
CONTINUOUS
0
LAYER
2
C-STORM-PIPE
70
0
62
5
6
CONTINUOUS
0
LAYER
2
C-MH
70
0
62
5
6
CONTINUOUS
0
LAYER
2
C-CLEARANCE
70
0
62
2
6
CONTINUOUS
0
ENDTAB
0
ENDSEC
0
SECTION
2
ENTITIES
0
TEXT
5
A001
8
C-TITLE
10
5000.0
20
-5000.0
40
600.0
1
INDUSTRIAL SUBSTATION SITE 01 - CIVIL LAYOUT REV A
0
LINE
5
A101
8
C-BOUNDARY
10
0.0
20
0.0
11
140000.0
21
0.0
0
LINE
5
A201
8
C-TRACK
10
10000.0
20
2400.0
11
130000.0
21
2400.0
0
TEXT
5
A202
8
C-TEXT
10
65000.0
20
2800.0
40
400.0
1
Track_A
0
LINE
5
A203
8
C-TRACK
10
10000.0
20
17400.0
11
130000.0
21
17400.0
0
TEXT
5
A204
8
C-TEXT
10
65000.0
20
17800.0
40
400.0
1
Track_B
0
INSERT
5
A301
8
C-MH
2
MH_BLOCK
66
1
10
15000.0
20
42500.0
0
ATTRIB
5
A302
8
C-MH
2
TAG
1
MH_01
0
ATTRIB
5
A303
8
C-MH
2
INVERT_M
1
1.850
0
ATTRIB
5
A304
8
C-MH
2
GROUND_M
1
3.500
0
SEQEND
0
INSERT
5
A311
8
C-MH
2
MH_BLOCK
66
1
10
95000.0
20
42500.0
0
ATTRIB
5
A312
8
C-MH
2
TAG
1
MH_02
0
ATTRIB
5
A313
8
C-MH
2
INVERT_M
1
1.650
0
ATTRIB
5
A314
8
C-MH
2
GROUND_M
1
3.500
0
SEQEND
0
LINE
5
A401
8
C-STORM-PIPE
10
15000.0
20
42500.0
11
95000.0
21
42500.0
0
LWPOLYLINE
5
A501
8
C-TRENCH-11KV
90
3
70
0
10
15000.0
20
42050.0
10
110000.0
20
42050.0
10
110000.0
20
34500.0
0
LWPOLYLINE
5
A601
8
C-CLEARANCE
90
4
70
1
10
116000.0
20
37500.0
10
128000.0
20
37500.0
10
128000.0
20
41000.0
10
116000.0
20
41000.0
0
ENDSEC
0
EOF
"#
    .to_string()
}

fn sample_substation_sld_dxf_with_defect() -> String {
    // 3-Phase Industrial Substation Power SLD AutoCAD DXF (11kV -> 690V, 2500kVA TX,
    // 220m main feeder deliberately undersized at 1x(3x185mm2) Cu -> ampacity + voltage drop failure!)
    r#"0
SECTION
2
HEADER
9
$ACADVER
1
AC1015
9
$INSUNITS
70
4
0
ENDSEC
0
SECTION
2
TABLES
0
TABLE
2
LAYER
70
2
0
LAYER
2
E-SLD-EQUIP
70
0
62
7
6
CONTINUOUS
0
LAYER
2
E-TITLE
70
0
62
7
6
CONTINUOUS
0
ENDTAB
0
ENDSEC
0
SECTION
2
ENTITIES
0
TEXT
5
B001
8
E-TITLE
10
0.0
20
-2000.0
40
500.0
1
SUBSTATION 01 - 11KV/690V POWER SLD REV A
0
INSERT
5
B101
8
E-SLD-EQUIP
2
SLD_BUS
66
1
10
10000.0
20
20000.0
0
ATTRIB
5
B102
8
E-SLD-EQUIP
2
TAG
1
SUB_690V
0
ATTRIB
5
B103
8
E-SLD-EQUIP
2
VOLTAGE_V
1
690
0
ATTRIB
5
B104
8
E-SLD-EQUIP
2
RATING_A
1
2500
0
ATTRIB
5
B105
8
E-SLD-EQUIP
2
ICU_KA
1
65
0
ATTRIB
5
B106
8
E-SLD-EQUIP
2
TIER
1
main
0
SEQEND
0
INSERT
5
B111
8
E-SLD-EQUIP
2
SLD_BUS
66
1
10
10000.0
20
10000.0
0
ATTRIB
5
B112
8
E-SLD-EQUIP
2
TAG
1
MCC_BUS
0
ATTRIB
5
B113
8
E-SLD-EQUIP
2
VOLTAGE_V
1
690
0
ATTRIB
5
B114
8
E-SLD-EQUIP
2
RATING_A
1
2000
0
ATTRIB
5
B115
8
E-SLD-EQUIP
2
ICU_KA
1
65
0
ATTRIB
5
B116
8
E-SLD-EQUIP
2
TIER
1
sub
0
SEQEND
0
INSERT
5
B201
8
E-SLD-EQUIP
2
SLD_XFMR
66
1
10
10000.0
20
30000.0
0
ATTRIB
5
B202
8
E-SLD-EQUIP
2
TAG
1
TX_SUB01
0
ATTRIB
5
B203
8
E-SLD-EQUIP
2
KVA
1
2500
0
ATTRIB
5
B204
8
E-SLD-EQUIP
2
HV_KV
1
11.0
0
ATTRIB
5
B205
8
E-SLD-EQUIP
2
LV_V
1
690
0
ATTRIB
5
B206
8
E-SLD-EQUIP
2
UK_PCT
1
6.0
0
ATTRIB
5
B207
8
E-SLD-EQUIP
2
BUS
1
SUB_690V
0
ATTRIB
5
B208
8
E-SLD-EQUIP
2
INCOMER_A
1
2500
0
ATTRIB
5
B209
8
E-SLD-EQUIP
2
ICU_KA
1
65
0
SEQEND
0
INSERT
5
B301
8
E-SLD-EQUIP
2
SLD_CABLE_FEEDER
66
1
10
10000.0
20
15000.0
0
ATTRIB
5
B302
8
E-SLD-EQUIP
2
TAG
1
FDR_MCC01
0
ATTRIB
5
B303
8
E-SLD-EQUIP
2
FROM_BUS
1
SUB_690V
0
ATTRIB
5
B304
8
E-SLD-EQUIP
2
TO_BUS
1
MCC_BUS
0
ATTRIB
5
B305
8
E-SLD-EQUIP
2
RATING_A
1
1600
0
ATTRIB
5
B306
8
E-SLD-EQUIP
2
ICU_KA
1
65
0
ATTRIB
5
B307
8
E-SLD-EQUIP
2
CABLE
1
1x(3x185mm2) Cu
0
ATTRIB
5
B308
8
E-SLD-EQUIP
2
LENGTH_M
1
220.0
0
SEQEND
0
INSERT
5
B401
8
E-SLD-EQUIP
2
SLD_VFD_MOTOR
66
1
10
5000.0
20
4000.0
0
ATTRIB
5
B402
8
E-SLD-EQUIP
2
TAG
1
VFD_DRIVE1
0
ATTRIB
5
B403
8
E-SLD-EQUIP
2
BUS
1
MCC_BUS
0
ATTRIB
5
B404
8
E-SLD-EQUIP
2
KW
1
650.0
0
ATTRIB
5
B405
8
E-SLD-EQUIP
2
PF
1
0.95
0
ATTRIB
5
B406
8
E-SLD-EQUIP
2
RATING_A
1
800
0
ATTRIB
5
B407
8
E-SLD-EQUIP
2
ICU_KA
1
50
0
ATTRIB
5
B408
8
E-SLD-EQUIP
2
CABLE
1
2x(3x240mm2) Cu
0
ATTRIB
5
B409
8
E-SLD-EQUIP
2
LENGTH_M
1
30.0
0
SEQEND
0
INSERT
5
B411
8
E-SLD-EQUIP
2
SLD_VFD_MOTOR
66
1
10
15000.0
20
4000.0
0
ATTRIB
5
B412
8
E-SLD-EQUIP
2
TAG
1
VFD_DRIVE2
0
ATTRIB
5
B413
8
E-SLD-EQUIP
2
BUS
1
MCC_BUS
0
ATTRIB
5
B414
8
E-SLD-EQUIP
2
KW
1
280.0
0
ATTRIB
5
B415
8
E-SLD-EQUIP
2
PF
1
0.92
0
ATTRIB
5
B416
8
E-SLD-EQUIP
2
RATING_A
1
400
0
ATTRIB
5
B417
8
E-SLD-EQUIP
2
ICU_KA
1
50
0
ATTRIB
5
B418
8
E-SLD-EQUIP
2
CABLE
1
1x(3x240mm2) Cu
0
ATTRIB
5
B419
8
E-SLD-EQUIP
2
LENGTH_M
1
35.0
0
SEQEND
0
ENDSEC
0
EOF
"#
    .to_string()
}

#[test]
fn substation_site_civil_reference_passes_all_6_checks_and_exports_svg_dxf() {
    let src = fs::read_to_string("examples/substation_site_civil.edl").unwrap();
    let ir = compile_source("examples/substation_site_civil.edl", &src).unwrap();
    assert_eq!(ir.project.domain, "civil");
    assert!(!ir.project.has_errors, "unexpected errors: {:?}", ir.diagnostics);
    assert_eq!(ir.evidence.len(), 6);
    for ev in &ir.evidence {
        assert_eq!(
            ev.status,
            VerificationStatus::ExactlyChecked,
            "rule {} failed: {}",
            ev.check_id,
            ev.details
        );
    }
    let svg = render_svg(&ir, true);
    assert!(svg.contains("ALL CHECKS EXACTLY_CHECKED"));
    assert!(svg.contains("MV_11KV_Feeder"));
    let dxf = export_dxf(&ir);
    assert!(dxf.contains("C-TRACK"));
    assert!(dxf.contains("C-TRENCH"));
    assert!(dxf.contains("C-DRAIN"));
}

#[test]
fn empty_civil_works_fails_instead_of_vacuous_pass() {
    let src = r#"project "EmptyCivil" { units: mm  civil_works Empty {} }"#;
    let ir = compile_source("empty_civil.edl", src).unwrap();
    assert!(ir.project.has_errors);
    assert!(ir.diagnostics.iter().any(|d| d.code == "E_CIVIL_EMPTY"));
}

#[test]
fn autocad_dxf_civil_full_loop_ingest_audit_iterate_and_surgical_patch_back() {
    let tmp = std::env::temp_dir().join("edl_test_dxf_civil_loop");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let orig_dxf = tmp.join("site01_civil_revA.dxf");
    fs::write(&orig_dxf, sample_substation_civil_dxf_with_defects()).unwrap();

    let raw = fs::read_to_string(&orig_dxf).unwrap();
    let doc = parse_dxf_document(&raw);
    let inv = inspect_dxf_doc("site01_civil_revA.dxf", &doc, &DxfMappingProfile::default());
    assert_eq!(inv.detected_domain, "civil");
    assert_eq!(inv.block_inserts.len(), 2);

    let lift_dir = tmp.join("lifted");
    let rep = lift_dxf_project(&orig_dxf, &lift_dir, Some("auto"), None).unwrap();
    assert_eq!(rep.domain, "civil");
    assert!(rep.lifted_entities >= 7);

    let lifted_src = fs::read_to_string(&rep.edl_path).unwrap();
    let bad_ir = compile_source("lifted_civil.edl", &lifted_src).unwrap();
    assert!(bad_ir.project.has_errors);
    let codes: Vec<&str> = bad_ir.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(codes.contains(&"E_CIVIL_BOUNDARY_SETBACK"), "missing C2 catch: {codes:?}");
    assert!(codes.contains(&"E_CIVIL_UTILITY_SEPARATION"), "missing C4 catch: {codes:?}");
    assert!(codes.contains(&"E_CIVIL_DRAIN_SLOPE"), "missing C5 catch: {codes:?}");

    let fixed_src = lifted_src
        .replace("2400.0mm", "3500.0mm")
        .replace("17400.0mm", "18500.0mm")
        .replace("42050.0mm", "38000.0mm")
        .replace("invert_level: 1.650m", "invert_level: 1.350m");
    let fixed_ir = compile_source("fixed_civil.edl", &fixed_src).unwrap();
    assert!(
        !fixed_ir.project.has_errors,
        "fixed civil should have 0 errors, got: {:?}",
        fixed_ir.diagnostics
    );
    assert_eq!(fixed_ir.evidence.len(), 6);
    assert!(fixed_ir
        .evidence
        .iter()
        .all(|e| e.status == VerificationStatus::ExactlyChecked));

    let out_dxf = tmp.join("site01_civil_revB.dxf");
    let ecn_md = tmp.join("site01_ecn.md");
    let patch_rep = patch_dxf_from_ir(
        &fixed_ir,
        &orig_dxf,
        &rep.lock_path,
        &out_dxf,
        Some(&ecn_md),
    )
    .unwrap();

    assert_eq!(patch_rep.remaining_violations.len(), 0);
    assert!(patch_rep.changes.len() >= 4);

    let patched_text = fs::read_to_string(&out_dxf).unwrap();
    assert!(patched_text.contains("INDUSTRIAL SUBSTATION SITE 01 - CIVIL LAYOUT REV A"));
    assert!(patched_text.contains("3500.000"));
    assert!(patched_text.contains("38000.000"));
    assert!(patched_text.contains("EDL_REDLINE_REV"));
    assert!(patched_text.contains("REV-01"));

    let reparsed = parse_dxf_document(&patched_text);
    assert!(reparsed.entities.len() > doc.entities.len());
    let mh02_inv = reparsed
        .entities
        .iter()
        .find_map(|e| match &e.geom {
            DxfGeom::Insert { attribs, .. }
                if attribs.iter().any(|a| a.tag == "TAG" && a.value == "MH_02") =>
            {
                attribs.iter().find(|a| a.tag == "INVERT_M").map(|a| a.value.clone())
            }
            _ => None,
        })
        .expect("MH_02 INSERT with INVERT_M should exist in patched DXF");
    assert_eq!(mh02_inv, "1.350");

    let ecn_text = fs::read_to_string(&ecn_md).unwrap();
    assert!(ecn_text.contains("EDL Engineering Change Notice"));
    assert!(ecn_text.contains("ATTRIB:INVERT_M"));
    assert!(ecn_text.contains("ExactlyChecked"));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn autocad_dxf_substation_power_sld_full_loop_catches_feeder_vd_and_patches_attrib() {
    let tmp = std::env::temp_dir().join("edl_test_dxf_sld_loop");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let orig_dxf = tmp.join("sub01_sld_revA.dxf");
    fs::write(&orig_dxf, sample_substation_sld_dxf_with_defect()).unwrap();

    let lift_dir = tmp.join("lifted");
    let rep = lift_dxf_project(&orig_dxf, &lift_dir, Some("auto"), None).unwrap();
    assert_eq!(rep.domain, "elec.sld");

    let lifted_src = fs::read_to_string(&rep.edl_path).unwrap();
    let bad_ir = compile_source("lifted_sld.edl", &lifted_src).unwrap();
    assert!(bad_ir.project.has_errors);
    let codes: Vec<&str> = bad_ir.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(
        codes.contains(&"E_SLD_CABLE_UNDERSIZED") || codes.contains(&"E_SLD_VOLTAGE_DROP"),
        "expected cable ampacity / voltage-drop catch: {codes:?}"
    );

    let fixed_src = lifted_src
        .replace("cable: \"1x(3x185mm2) Cu\"", "cable: \"5x(3x240mm2) Cu\"")
        .replace("area_mm2: 185\n      parallel_runs: 1", "area_mm2: 240\n      parallel_runs: 5");
    let fixed_ir = compile_source("fixed_sld.edl", &fixed_src).unwrap();
    assert!(
        !fixed_ir.project.has_errors,
        "fixed substation SLD should pass all IEC 60909 / 60364 proofs, got: {:?}",
        fixed_ir.diagnostics
    );

    let out_dxf = tmp.join("sub01_sld_revB.dxf");
    let ecn_md = tmp.join("sub01_sld_ecn.md");
    let patch_rep = patch_dxf_from_ir(
        &fixed_ir,
        &orig_dxf,
        &rep.lock_path,
        &out_dxf,
        Some(&ecn_md),
    )
    .unwrap();
    assert_eq!(patch_rep.changes.len(), 1);
    assert_eq!(patch_rep.changes[0].edl_id, "FDR_MCC01");
    assert_eq!(patch_rep.changes[0].change_kind, "ATTRIB:CABLE");
    assert_eq!(patch_rep.changes[0].after, "5x(3x240mm2) Cu");

    let patched_text = fs::read_to_string(&out_dxf).unwrap();
    assert!(patched_text.contains("SUBSTATION 01 - 11KV/690V POWER SLD REV A"));
    assert!(patched_text.contains("EDL_REDLINE_REV"));
    let reparsed = parse_dxf_document(&patched_text);
    let fdr_cable = reparsed
        .entities
        .iter()
        .find_map(|e| match &e.geom {
            DxfGeom::Insert { attribs, .. }
                if attribs.iter().any(|a| a.tag == "TAG" && a.value == "FDR_MCC01") =>
            {
                attribs.iter().find(|a| a.tag == "CABLE").map(|a| a.value.clone())
            }
            _ => None,
        })
        .expect("FDR_MCC01 INSERT with CABLE should exist in patched DXF");
    assert_eq!(fdr_cable, "5x(3x240mm2) Cu");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn autocad_dxf_substation_arch_floorplan_lifts_and_verifies() {
    let tmp = std::env::temp_dir().join("edl_test_dxf_arch_loop");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();

    let arch_dxf = r#"0
SECTION
2
HEADER
9
$ACADVER
1
AC1015
9
$INSUNITS
70
4
0
ENDSEC
0
SECTION
2
ENTITIES
0
LWPOLYLINE
5
C101
8
A-ROOM
90
4
70
1
10
0.0
20
0.0
10
6000.0
20
0.0
10
6000.0
20
4500.0
10
0.0
20
4500.0
0
TEXT
5
C102
8
A-TEXT
10
2500.0
20
2200.0
40
250.0
1
MV_Switchgear
0
LWPOLYLINE
5
C201
8
A-ROOM
90
4
70
1
10
6120.0
20
0.0
10
10120.0
20
0.0
10
10120.0
20
4500.0
10
6120.0
20
4500.0
0
TEXT
5
C202
8
A-TEXT
10
8000.0
20
2200.0
40
250.0
1
Control_Room
0
ENDSEC
0
EOF
"#;
    let orig_dxf = tmp.join("substation_arch.dxf");
    fs::write(&orig_dxf, arch_dxf).unwrap();

    let lift_dir = tmp.join("lifted");
    let rep = lift_dxf_project(&orig_dxf, &lift_dir, Some("auto"), None).unwrap();
    assert_eq!(rep.domain, "arch");
    assert_eq!(rep.lifted_entities, 2);

    let lifted_src = fs::read_to_string(&rep.edl_path).unwrap();
    let ir = compile_source("substation_arch.edl", &lifted_src).unwrap();
    assert!(!ir.project.has_errors, "arch lift errors: {:?}", ir.diagnostics);
    assert_eq!(ir.project.room_count, 2);
    assert!(ir.project.remaining_dof.is_empty());

    let _ = fs::remove_dir_all(&tmp);
}
