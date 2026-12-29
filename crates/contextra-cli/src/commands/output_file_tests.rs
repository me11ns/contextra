use super::*;

#[test]
fn settle_behaelt_ausgabe_und_fachlichen_code() {
    let failed = || Err(CliError::internal("Bericht weg".into(), "h".into()));
    let err = settle("out".into(), EXIT_FINDING, None, failed()).unwrap_err();
    assert_eq!((err.exit_code(), err.stdout()), (EXIT_FINDING, Some("out")));
    let err = settle("out".into(), 0, None, failed()).unwrap_err();
    assert_eq!((err.exit_code(), err.stdout()), (1, Some("out")));
    let close = close_failure(&ContextraError::Conflict("pending unlink".into()));
    let err = settle("out".into(), 0, Some(close), failed()).unwrap_err();
    assert_eq!((err.exit_code(), err.stdout()), (EXIT_FINDING, Some("out")));
}

#[test]
fn sperre_in_ausnahmen_ist_nie_purged() {
    let hold = [ErasureException::LegalHold {
        checkpoint: "c".into(),
    }];
    let stage = held_stage(Some(EraseStage::Purged), &hold);
    assert_eq!(
        erase_exit(false, &[], stage, EraseStage::Purged),
        EXIT_POLICY
    );
    assert_eq!(
        held_stage(Some(EraseStage::Purged), &[]),
        Some(EraseStage::Purged)
    );
}
