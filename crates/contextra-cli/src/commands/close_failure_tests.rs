use super::*;

#[test]
fn rest_auf_der_platte_wird_nicht_als_fremder_prozess_gemeldet() {
    let error = ContextraError::Conflict("erasure pending unlink: 1 file(s) still held".into());
    let cli = close_failure(&error);
    assert_eq!(cli.exit_code(), EXIT_FINDING);
    assert!(
        cli.message().starts_with("Geschriebenes ist dauerhaft"),
        "{cli:?}"
    );
    assert!(cli.message().contains("pending unlink"), "{cli:?}");
    assert!(!cli.hint().contains("Anderer Prozess"), "{cli:?}");
}

#[test]
fn andere_fehler_behaupten_keine_dauerhaftigkeit() {
    let error = ContextraError::Storage("flush".into());
    assert_eq!(close_failure(&error), CliError::from_contextra(&error));
}

#[test]
fn apply_close_error_gibt_close_fehler_vorrang_und_behaelt_ausgabe() {
    let err = close_failure(&ContextraError::Conflict("pending unlink".into()));
    for code in [0u8, 3, 6, 7, 10] {
        let res = apply_close_error("{\"k\":1}".into(), code, Some(err.clone()));
        assert_eq!(res, Err(err.clone().with_stdout("{\"k\":1}".into())));
    }
    assert_eq!(
        apply_close_error("ok".into(), 3, None),
        Ok(("ok".into(), 3))
    );
}
