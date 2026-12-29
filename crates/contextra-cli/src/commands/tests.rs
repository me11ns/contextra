use super::*;

#[test]
fn erase_exit_meldet_erfolg_nur_mit_erreichter_stufe() {
    let purged = Some(EraseStage::Purged);
    let target = EraseStage::Purged;
    assert_eq!(erase_exit(false, &[], purged, target), 0);
    let retired = EraseStage::Retired;
    assert_eq!(erase_exit(false, &[], Some(retired), retired), 0);
    let crypto = EraseStage::CryptoErased;
    assert_eq!(erase_exit(false, &[], Some(crypto), crypto), 0);
    // Ohne Fehler je Quelle, aber nicht am Ziel: nie Erfolg; `Restricted` ergibt Policy (10).
    for stage in [None, Some(EraseStage::Purging)] {
        assert_eq!(
            erase_exit(false, &[], stage, target),
            EXIT_FINDING,
            "{stage:?}"
        );
    }
    assert_eq!(
        erase_exit(false, &[], Some(EraseStage::Restricted), target),
        EXIT_POLICY
    );
    assert_eq!(erase_exit(true, &[3], None, target), EXIT_FINDING);
    assert_eq!(erase_exit(false, &[3, 10], None, target), 3);
    assert_eq!(erase_exit(false, &[10], None, target), 10);
    // Ein unklarer Ausgang verschwindet nicht hinter „nicht gefunden“.
    assert_eq!(
        erase_exit(false, &[3, EXIT_FINDING], None, target),
        EXIT_FINDING
    );
}

#[test]
fn verify_erased_exit_restricted_und_legal_hold_sind_policy() {
    let hold = [ErasureException::LegalHold {
        checkpoint: "c".into(),
    }];
    let purged = ErasureEvidence::Purged {
        erasure_id: "e1".into(),
        completed_at_ms: 1,
        basis: contextra::PurgeBasis::ContentScan,
    };
    assert_eq!(verify_erased_exit(&purged, false, &[]), 0);
    assert_eq!(verify_erased_exit(&purged, true, &[]), EXIT_FINDING);
    assert_eq!(verify_erased_exit(&purged, false, &hold), EXIT_POLICY);
    assert_eq!(
        verify_erased_exit(&ErasureEvidence::Restricted, false, &[]),
        EXIT_POLICY
    );
    assert_eq!(verify_erased_exit(&ErasureEvidence::Unknown, false, &[]), 3);
    assert_eq!(
        verify_erased_exit(&ErasureEvidence::Pending, false, &[]),
        EXIT_FINDING
    );
}

#[test]
fn doctor_meldet_ueberfaellige_daten() {
    let frist = PurgeDeadline::Base.duration().as_secs();
    let now = 10 * frist;
    let mut report = DoctorReport::default();
    report.retired_records = 1;
    report.oldest_retired_at_ms = Some((now - frist + 1) * 1000);
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        0,
        "innerhalb der Frist"
    );
    report.oldest_retired_at_ms = Some(now * 1000 + 999);
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        0,
        "in derselben Sekunde"
    );
    report.oldest_retired_at_ms = Some((now - frist) * 1000);
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        EXIT_FINDING,
        "Frist erreicht"
    );
    report.oldest_retired_at_ms = Some((now + 1) * 1000);
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        EXIT_FINDING,
        "Uhr zurückgestellt"
    );
    report.oldest_retired_at_ms = None;
    report.retired_age_unknown = 1;
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        EXIT_FINDING,
        "Alter unbekannt"
    );
}

#[test]
fn b598_b812_profile_regulated_enforces_24h_deadline() {
    let h24 = PurgeDeadline::Regulated.duration().as_secs();
    let h25 = h24 + 3600;
    let now = 100 * h24;
    let mut report = DoctorReport::default();
    report.retired_records = 1;

    // 23 h 59 m 59 s alt: auch in `Regulated` noch innerhalb der 24-h-Frist.
    report.oldest_retired_at_ms = Some((now - h24 + 1) * 1000);
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Regulated, now),
        0,
        "unter 24 h noch im Rahmen"
    );
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        0,
        "unter 7 d im Rahmen"
    );

    // 25 h alt: in `Standard` (7 d) ok, in `Regulated` (24 h) überfällig -> Exit 7.
    report.oldest_retired_at_ms = Some((now - h25) * 1000);
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Standard, now),
        0,
        "25 h ist unter 7 d"
    );
    assert_eq!(
        doctor_exit(&report, DeploymentProfile::Regulated, now),
        EXIT_FINDING,
        "25 h überschreitet 24 h in Regulated"
    );
}
