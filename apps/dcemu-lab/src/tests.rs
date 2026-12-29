//! Unit tests for `dcemu-lab` CLI parsing, identification, stratification,
//! unattended schedules, session stepping, and summary aggregation.

use std::path::PathBuf;

use dc_bus::config::Region;
use dc_bus::traits::{DiscFormat, DiscIdentity};
use forge_lab::report::{Outcome, Stage};

use crate::identify::{
    TitleIdentity, infer_region, is_skipped_name, release_word, stratify_sample,
};
use crate::run;
use crate::session::{DcSession, controller_input_for_buttons};
use crate::sweep::{Record, summarize_records, unattended_buttons};

#[test]
fn help_and_version_commands_succeed() {
    for flag in ["help", "--help", "-h", "--version", "-V"] {
        assert!(run(&[flag.to_owned()]).is_ok(), "flag '{flag}' should succeed");
    }
    assert!(run(&[]).is_ok());
}

#[test]
fn unknown_subcommand_returns_error() {
    assert!(run(&["bogus".to_owned()]).is_err());
}

#[test]
fn release_word_and_region_inference_handle_dreamcast_headers() {
    assert_eq!(release_word("V1.001"), "v1-001");
    assert_eq!(release_word(""), "0");
    assert_eq!(infer_region("JUE"), Region::Usa);
    assert_eq!(infer_region("E"), Region::Europe);
    assert_eq!(infer_region("J"), Region::Japan);
}

#[test]
fn bios_and_enhancement_chip_names_are_skipped() {
    assert!(is_skipped_name(&PathBuf::from("/games/[BIOS] Dreamcast.bin")));
    assert!(is_skipped_name(&PathBuf::from("/games/Chip (Enhancement Chip).bin")));
    assert!(!is_skipped_name(&PathBuf::from("/games/Sonic Adventure (USA).chd")));
}

#[test]
fn stratify_sample_spreads_deterministically_across_library() {
    let files: Vec<PathBuf> = (0..10).map(|i| PathBuf::from(format!("game_{i:02}.chd"))).collect();
    let sample = stratify_sample(files.clone(), Some(4));
    assert_eq!(sample.len(), 4);
    assert_eq!(sample[0], PathBuf::from("game_00.chd"));
    assert_eq!(sample[3], PathBuf::from("game_09.chd"));
    assert_eq!(stratify_sample(files.clone(), Some(20)).len(), 10);
}

#[test]
fn controller_button_mapping_rejects_unknown_names() {
    let ok = controller_input_for_buttons(&["start".into(), "a".into(), "stick_right".into()]);
    assert!(ok.is_ok());
    let input = ok.unwrap();
    assert_eq!(input.stick_x, 0xFF);
    assert!(controller_input_for_buttons(&["not_a_button".into()]).is_err());
}

#[test]
fn unattended_schedule_holds_off_until_after_first_picture() {
    assert!(unattended_buttons(0, false).is_empty());
    assert!(unattended_buttons(239, false).is_empty());
    assert_eq!(unattended_buttons(240, false), vec!["start".to_owned()]);
    assert_eq!(unattended_buttons(340, false), vec!["a".to_owned()]);
}

#[test]
fn binary_session_steps_and_roundtrips_savestate() {
    let core_id = DiscIdentity {
        id: "0123456789abcdef0123456789abcdef01234567".into(),
        title: "Synthetic".into(),
        version: "V1.000".into(),
        area_symbols: "U".into(),
        boot_filename: "1ST_READ.BIN".into(),
        format: Some(DiscFormat::Bin),
        ..DiscIdentity::default()
    };
    let ident = TitleIdentity::from_disc(core_id, "synthetic");
    // SH-4 infinite loop: BRA -2; NOP
    let mut sess = DcSession::from_binary(&[0xFE, 0xAF, 0x09, 0x00], ident).expect("session");
    sess.step_frame();
    let state = sess.save_state();
    sess.step_frame();
    sess.load_state(&state).expect("load state");
    assert_eq!(sess.frames(), 2);
}

#[test]
fn summary_groups_outcomes_and_counts_wince_and_audio() {
    let make_id = |id: &str, boot: &str| {
        TitleIdentity::from_disc(
            DiscIdentity {
                id: id.into(),
                title: id.into(),
                version: "V1.000".into(),
                boot_filename: boot.into(),
                ..DiscIdentity::default()
            },
            id,
        )
    };
    let mut a = Record::new("0123456789ab", &make_id("game_a", "1ST_READ.BIN"));
    a.outcome = Outcome::Running;
    a.first_picture = Some(2.0);
    a.audio_peak = Some(1024);
    a.renders = Some(120);

    let mut b = Record::new("0123456789ab", &make_id("game_b", "0WINCEOS.BIN"));
    b.outcome = Outcome::Running;
    b.first_picture = None;
    b.audio_peak = Some(0);
    b.renders = Some(0);

    let mut c = Record::new("0123456789ab", &make_id("game_c", "1ST_READ.BIN"));
    c.outcome = Outcome::Crashed;
    c.why = "thread main panicked at index 5".into();

    let report = summarize_records(&[a, b, c]);
    assert_eq!(report.total, 3);
    assert_eq!(report.with_picture, 1);
    assert_eq!(report.audible, 1);
    assert_eq!(report.silent, vec!["game_b".to_owned()]);
    assert_eq!(report.zero_renders, 1);
    assert_eq!(report.wince_total, 1);
    assert_eq!(report.wince_picture, 0);
    assert_eq!(report.stages[0], (Stage::Nothing, 2));
    assert_eq!(report.stages[1], (Stage::Picture, 1));
}
