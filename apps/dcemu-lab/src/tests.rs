//! Unit tests for `dcemu-lab` CLI parsing, identification, stratification,
//! unattended schedules, session stepping, and summary aggregation.

use std::path::PathBuf;

use dc_bus::config::Region;
use dc_bus::traits::{DiscFormat, DiscIdentity};
use forge_lab::picture::Control;
use forge_lab::report::{Outcome, Stage, Who};

use crate::games;
use crate::identify::{
    TitleIdentity, infer_region, is_skipped_name, release_word, stratify_sample,
};
use crate::run;
use crate::session::{DcSession, compare_control_frames, controller_input_for_buttons};
use crate::sweep::{Record, summarize_records, unattended_buttons, vouch_with_commit};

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
fn games_list_is_valid() {
    games::check(games::GAMES).expect("apps/dcemu-lab/games.tsv must be valid");
    assert!(!games::all(games::GAMES).is_empty());
}

#[test]
fn unattended_schedule_holds_off_until_after_first_picture() {
    assert!(unattended_buttons(0, false).is_empty());
    assert!(unattended_buttons(239, false).is_empty());
    assert_eq!(unattended_buttons(240, false), vec!["start".to_owned()]);
    assert_eq!(unattended_buttons(340, false), vec!["a".to_owned()]);
    // Second half never presses start (avoids pausing gameplay)
    assert_eq!(unattended_buttons(240, true), vec!["a".to_owned()]);
    assert_eq!(unattended_buttons(260, true), vec!["stick_right".to_owned(), "right".to_owned()]);
}

#[test]
fn compare_control_frames_proves_directional_difference() {
    let make = |val: u8| (16usize, 16usize, vec![val; 16 * 16 * 4]);
    let idle = make(10);
    let left = make(120);
    let right = make(220);
    let control = compare_control_frames([&idle, &idle, &left, &left, &right, &right])
        .expect("control should measure");
    assert!(control.proven());
    assert!(compare_control_frames([&idle, &idle, &idle, &idle, &idle, &idle]).is_none());
}

#[test]
fn vouch_requires_proven_directional_control() {
    let dir = std::env::temp_dir().join(format!("dcemu-lab-vouch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let ident = TitleIdentity::from_disc(
        DiscIdentity {
            id: "0123456789abcdef0123456789abcdef01234567".into(),
            title: "Test".into(),
            version: "V1.000".into(),
            ..DiscIdentity::default()
        },
        "test",
    );
    let mut rec = Record::new("abcdef012345", &ident);
    rec.id = "test-game".into();
    rec.release = "usa-01234567".into();
    rec.outcome = Outcome::Running;
    rec.first_picture = Some(1.0);
    rec.control = Some(Control { noise: 0.0, left_right: 30.0, idle_input: 20.0 });
    rec.directions = false;
    let run_dir = rec.folder(&dir);
    std::fs::create_dir_all(&run_dir).unwrap();
    rec.write(&run_dir).unwrap();

    let vouch_file = dir.join("seen.json");
    std::fs::write(&vouch_file, r#"{"in-game":["test-game-usa-01234567"]}"#).unwrap();
    assert!(vouch_with_commit(&vouch_file, Who::Agent, &dir, "abcdef012345").is_err());

    rec.directions = true;
    rec.write(&run_dir).unwrap();
    assert_eq!(vouch_with_commit(&vouch_file, Who::Agent, &dir, "abcdef012345").unwrap(), (1, 0));
    let updated = Record::read(&run_dir).unwrap();
    assert_eq!(updated.vouched, Some(Who::Agent));
    assert_eq!(updated.stage(), Stage::InGame);

    let _ = std::fs::remove_dir_all(&dir);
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
