use edl::compile_source;
use edl::core::ir::VerificationStatus;

#[test]
fn mep_elec_rejects_13a_mains_feeding_20a_load_and_40a_on_undersized_cable() {
    // 1. 13A main breaker feeding 20A total load across two valid branch circuits (4600W @ 230V = 20A > 13A),
    //    AND note verify {} ONLY lists `wet_zone_clearance` — strict M1 physics MUST still run and catch it!
    let src_13a_overload = r#"
project "Overloaded_13A_Mains" {
  units: mm
  frame P: Frame2
  room Lab {
    role: habitable
    clear_size: (4000mm, 4000mm)
    anchor: southwest at P.origin
  }
  opening Door: door { host: exterior(Lab, south) width: 900mm offset: 400mm from start hinge: start swing: into Lab }
  building_electrical Install {
    supply: 230V 50Hz
    panel DB1 { host: wall(Lab, west) offset: 1500mm from start main_breaker: 13A }
    breaker C1: socket { from: DB1 rating: 13A cable: 2.5mm2 rcd: 30mA }
    breaker C2: socket { from: DB1 rating: 13A cable: 2.5mm2 rcd: 30mA }
    outlet S1: duplex { host: wall(Lab, north) offset: 1000mm from start height: 300mm load: 2300W circuit: C1 }
    outlet S2: duplex { host: wall(Lab, east)  offset: 1000mm from start height: 300mm load: 2300W circuit: C2 }
  }
  verify {
    require wet_zone_clearance
  }
}
"#;
    let ir = compile_source("overload_13a.edl", src_13a_overload).unwrap();
    assert!(ir.project.has_errors, "13A main feeding 20A load MUST fail!");
    assert!(
        ir.diagnostics.iter().any(|d| d.code == "E_MEP_PANEL_OVERLOAD"),
        "expected E_MEP_PANEL_OVERLOAD, got: {:?}",
        ir.diagnostics
    );

    // 2. 40A breaker on 2.5mm2 cable (Iz=24A < 40A), 40A branch downstream of 13A main,
    //    panel with 40A main on 2.5mm2 supply cable, and orphan outlet on unknown circuit!
    let src_40a_bad_cable = r#"
project "Undersized_40A_Cable" {
  units: mm
  frame P: Frame2
  room Lab {
    role: habitable
    clear_size: (4000mm, 4000mm)
    anchor: southwest at P.origin
  }
  opening Door: door { host: exterior(Lab, south) width: 900mm offset: 400mm from start hinge: start swing: into Lab }
  building_electrical Install {
    supply: 230V 50Hz
    panel DB_Small { host: wall(Lab, west) offset: 1200mm from start main_breaker: 13A }
    panel DB_Big   { host: wall(Lab, east) offset: 1200mm from start main_breaker: 40A cable: 2.5mm2 }
    breaker C_40A_BadCable: socket { from: DB_Small rating: 40A cable: 2.5mm2 rcd: 30mA }
    outlet S1: duplex { host: wall(Lab, north) offset: 1000mm from start height: 300mm load: 1000W circuit: C_40A_BadCable }
    outlet S_Orphan: duplex { host: wall(Lab, north) offset: 2500mm from start height: 300mm load: 2000W circuit: NONEXISTENT }
  }
}
"#;
    let ir2 = compile_source("bad_40a_cable.edl", src_40a_bad_cable).unwrap();
    assert!(ir2.project.has_errors);
    for expected in [
        "E_MEP_CABLE_UNDERSIZED",
        "E_MEP_BREAKER_EXCEEDS_MAIN",
        "E_MEP_PANEL_CABLE_UNDERSIZED",
        "E_MEP_UNKNOWN_CIRCUIT",
    ] {
        assert!(
            ir2.diagnostics.iter().any(|d| d.code == expected),
            "expected {expected}, got: {:?}",
            ir2.diagnostics
        );
    }

    // 3. 400V 3-phase supply with single-phase 230V outlets totaling 4600W (20A on L1, NOT 11.5A!) on 13A main!
    let src_400v_1p = r#"
project "Supply400V_1P_Load" {
  units: mm
  frame P: Frame2
  room Lab {
    role: habitable
    clear_size: (4000mm, 4000mm)
    anchor: southwest at P.origin
  }
  opening Door: door { host: exterior(Lab, south) width: 900mm offset: 400mm from start hinge: start swing: into Lab }
  building_electrical Install {
    supply: 400V 50Hz
    panel DB1 { host: wall(Lab, west) offset: 1500mm from start main_breaker: 13A }
    breaker C1: socket { from: DB1 rating: 13A phase: L1 cable: 2.5mm2 rcd: 30mA }
    breaker C2: socket { from: DB1 rating: 13A phase: L1 cable: 2.5mm2 rcd: 30mA }
    outlet S1: duplex { host: wall(Lab, north) offset: 1000mm from start height: 300mm load: 2300W circuit: C1 }
    outlet S2: duplex { host: wall(Lab, east)  offset: 1000mm from start height: 300mm load: 2300W circuit: C2 }
  }
}
"#;
    let ir3 = compile_source("supply_400v_1p.edl", src_400v_1p).unwrap();
    assert!(
        ir3.diagnostics.iter().any(|d| d.code == "E_MEP_PANEL_OVERLOAD"),
        "4600W on L1 of 400V supply is 20A > 13A main, got: {:?}",
        ir3.diagnostics
    );
}

#[test]
fn power_sld_rejects_13a_mains_feeding_20a_and_40a_cable_mismatch_without_area_mm2() {
    // 1. 13A single-phase utility mains feeding 4.6kW (20A > 13A) + 40A breaker on "Cu 3x1.5" WITHOUT area_mm2!
    let src = r#"
project "SLD_13A_Overload_And_40A_Small_Cable" {
  units: mm
  power_sld SmallBoard {
    bus MAIN { voltage_v: 230  system: "1P TN-S"  rating_a: 63  icu_ka: 10  tier: main }
    source MAINS: utility {
      rating_kva: 10  uk_pct: 4.0  lv_v: 230
      bus: MAIN  incomer: Q_MAIN  incomer_a: 13  icu_ka: 10
      cable: "Cu 3x1.5"
    }
    load Heater1: general {
      bus: MAIN  breaker: Q1  rating_a: 40  icu_ka: 10
      cable: "Cu 3x1.5"  length_m: 15  phases: 1  power_kw: 2.3  pf: 1.0  demand: 1.0
    }
    load Heater2: general {
      bus: MAIN  breaker: Q2  rating_a: 13  icu_ka: 10
      cable: "Cu 3x2.5"  area_mm2: 25  length_m: 15  phases: 1  power_kw: 2.3  pf: 1.0  demand: 1.0
    }
    load GhostLoad: general {
      bus: MISSING_BUS  breaker: Q3  rating_a: 10  icu_ka: 10
      cable: "Cu 3x1.5"  length_m: 10  phases: 1  power_kw: 1.0  pf: 1.0  demand: 1.0
    }
  }
}
"#;
    let ir = compile_source("sld_strict.edl", src).unwrap();
    assert!(ir.project.has_errors);
    for expected in [
        "E_SLD_INCOMER_OVERLOAD",
        "E_SLD_CABLE_UNDERSIZED",
        "E_SLD_BREAKER_EXCEEDS_INCOMER",
        "E_SLD_CABLE_SPEC_MISMATCH",
        "E_SLD_UNKNOWN_BUS",
    ] {
        assert!(
            ir.diagnostics.iter().any(|d| d.code == expected),
            "expected {expected}, got: {:?}",
            ir.diagnostics
        );
    }

    // 2. Source incomer 40A on undersized 2.5mm2 incoming cable MUST fail!
    let src_incomer_cable = r#"
project "SLD_40A_Undersized_Incomer_Cable" {
  units: mm
  power_sld Board {
    bus MAIN { voltage_v: 230  system: "1P TN-S"  rating_a: 63  icu_ka: 10  tier: main }
    source MAINS: utility {
      rating_kva: 15  uk_pct: 4.0  lv_v: 230
      bus: MAIN  incomer: Q_MAIN  incomer_a: 40  icu_ka: 10
      cable: "Cu 3x2.5"
    }
    load L1: general {
      bus: MAIN  breaker: Q1  rating_a: 16  icu_ka: 10
      cable: "Cu 3x2.5"  length_m: 10  phases: 1  power_kw: 2.0  pf: 1.0
    }
  }
}
"#;
    let ir_inc = compile_source("sld_40a_cable.edl", src_incomer_cable).unwrap();
    assert!(ir_inc.project.has_errors);
    assert!(
        ir_inc.diagnostics.iter().any(|d| d.code == "E_SLD_CABLE_UNDERSIZED"),
        "40A incoming breaker on 2.5mm2 cable (Iz=27A) MUST fail, got: {:?}",
        ir_inc.diagnostics
    );
}

#[test]
fn industrial_control_rejects_undersized_mcb_overload_and_cable_for_motor_fla() {
    let src = r#"
project "Undersized_Motor_Starter" {
  units: mm
  industrial_control BadPanel {
    supply_power: "400V 3Ph 50Hz"
    supply_control: "220V AC"
    breaker Q1: mcb_3p { rating: 13A }
    overload F2: thermal_3p { trip_a: 10A  aux_nc: ["95-96"] }
    contactor KM1: contactor_3p { rating: 12A  aux_no: ["13-14"] }
    pushbutton S0: nc { label: "STOP" }
    pushbutton S1: no { label: "START" }
    motor M1: motor_3p { power: 15kW }
    main_circuit {
      stages: [Q1, F2, KM1]
      cable: "Cu 3x1.5"
      load: M1
    }
    control_circuit {
      master_series: ["F2.95-96", "S0.1-2"]
      rung RUN { start: S1  latch: "KM1.13-14"  coil: KM1 }
    }
    check estop_deenergizes { device: S0 }
  }
}
"#;
    let ir = compile_source("bad_motor.edl", src).unwrap();
    assert!(ir.project.has_errors);
    for expected in [
        "E_IND_UNDERSIZED_BREAKER",
        "E_IND_UNDERSIZED_OVERLOAD",
        "E_IND_UNDERSIZED_CONTACTOR",
        "E_IND_CABLE_UNDERSIZED",
    ] {
        assert!(
            ir.diagnostics.iter().any(|d| d.code == expected),
            "expected {expected} for 15kW motor (~27.8A FLA), got: {:?}",
            ir.diagnostics
        );
    }
}

#[test]
fn electronics_enforces_e17_kelvin_separation_e18_current_budget_and_spi_sclk_clarity() {
    // 1. 4-pin MOSFET with KS shorted to S -> E17 MUST catch it!
    //    AND 12V supply with max_current: 13A driving 0.6ohm load (20A!) -> E18 MUST catch it!
    //    AND SPI_SCLK net MUST NOT emit false-positive W_ERC_MISSING_I2C_PULLUP!
    let src_bad = r#"
project "Strict_Elec_Physics" {
  units: mm
  circuit Main {
    component V1: regulator {
      value: "12V_SUPPLY"
      props { "max_current": "13A" }
      pin VOUT: power_out (12V)
      pin GND: ground
    }
    component R_LOAD: resistor {
      value: "0.6ohm"
      pin A: passive
      pin B: passive
    }
    component Q1: mosfet {
      value: "IMZA65R027M1H"
      pin D: passive
      pin G: input
      pin KS: passive
      pin S: passive
    }
    component U_DRV: ic {
      value: "DRIVER"
      pin VCC: power_in (12V)
      pin OUT: output
      pin SCLK_OUT: output
      pin GND: ground
    }
    component U_SPI: ic {
      value: "SPI_SLAVE"
      pin VCC: power_in (12V)
      pin SPI_SCLK: input
      pin GND: ground
    }
    component C1: capacitor {
      value: "100nF"
      pin A: passive
      pin B: passive
    }
    net V12 { connect: [V1.VOUT, R_LOAD.A, Q1.D, U_DRV.VCC, U_SPI.VCC, C1.A] }
    net GATE { connect: [U_DRV.OUT, Q1.G] }
    net SPI_SCLK { connect: [U_DRV.SCLK_OUT, U_SPI.SPI_SCLK] }
    net GND { connect: [V1.GND, R_LOAD.B, Q1.S, Q1.KS, U_DRV.GND, U_SPI.GND, C1.B] }
  }
}
"#;
    let ir = compile_source("strict_elec.edl", src_bad).unwrap();
    assert!(ir.project.has_errors);
    assert!(
        ir.diagnostics.iter().any(|d| d.code == "E_ERC_KELVIN_SOURCE_SHORT"),
        "expected E_ERC_KELVIN_SOURCE_SHORT, got: {:?}",
        ir.diagnostics
    );
    assert!(
        ir.diagnostics.iter().any(|d| d.code == "E_ERC_OVERCURRENT"),
        "expected E_ERC_OVERCURRENT (20A load on 13A supply), got: {:?}",
        ir.diagnostics
    );
    assert!(
        !ir.diagnostics.iter().any(|d| d.code == "W_ERC_MISSING_I2C_PULLUP"),
        "SPI_SCLK must NOT false-positive as I2C SCL, got: {:?}",
        ir.diagnostics
    );
}

#[test]
fn zero_vacuous_passes_across_all_domains_when_empty() {
    let cases = [
        ("empty_arch", r#"project "E" { units: mm }"#, "E_ARCH_EMPTY_DESIGN"),
        ("empty_elec", r#"project "E" { units: mm  circuit Main {} }"#, "E_ELEC_EMPTY_CIRCUIT"),
        (
            "empty_mep_elec",
            r#"project "E" { units: mm  frame P: Frame2  room R { clear_size: (3m, 3m) anchor: southwest at P.origin }  building_electrical B {} }"#,
            "E_MEP_EMPTY_INSTALLATION",
        ),
        (
            "empty_plumbing",
            r#"project "E" { units: mm  frame P: Frame2  room R { clear_size: (3m, 3m) anchor: southwest at P.origin }  building_plumbing P {} }"#,
            "E_PLUMB_EMPTY_DESIGN",
        ),
        ("empty_sld", r#"project "E" { units: mm  power_sld S {} }"#, "E_SLD_EMPTY_DESIGN"),
        (
            "empty_ind",
            r#"project "E" { units: mm  industrial_control I {} }"#,
            "E_IND_EMPTY_DESIGN",
        ),
        (
            "empty_civil",
            r#"project "E" { units: mm  civil_works C {} }"#,
            "E_CIVIL_EMPTY",
        ),
    ];

    for (name, src, expected_code) in cases {
        let ir = compile_source(&format!("{name}.edl"), src).unwrap();
        assert!(
            ir.project.has_errors,
            "case '{name}' MUST fail instead of passing vacuously!"
        );
        assert!(
            ir.diagnostics.iter().any(|d| d.code == expected_code),
            "case '{name}' expected '{expected_code}', got: {:?}",
            ir.diagnostics
        );
        // For purely empty standalone domains, NO domain evidence check may falsely claim ExactlyChecked/FormallyChecked!
        if !name.contains("mep_elec") && !name.contains("plumbing") {
            assert!(
                !ir.evidence.iter().any(|e| matches!(
                    e.status,
                    VerificationStatus::ExactlyChecked | VerificationStatus::FormallyChecked
                )),
                "case '{name}' had vacuous Checked evidence: {:?}",
                ir.evidence
            );
        }
    }
}
