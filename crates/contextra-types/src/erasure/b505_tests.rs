use super::*;

#[test]
fn ursache_bestimmt_die_klasse_und_bleibt_erhalten() {
    let corrupt = ErasureError::from(ContextraError::checksum_mismatch("sst", 0));
    assert_eq!(corrupt.kind(), LayerErrorKind::Permanent);
    assert!(matches!(
        ContextraError::from(corrupt),
        ContextraError::ChecksumMismatch(_)
    ));
    assert_eq!(
        ErasureError::Corrupt("holds.bin").kind(),
        LayerErrorKind::Permanent
    );
    let io = ContextraError::Io(std::io::Error::other("x"));
    assert_eq!(ErasureError::from(io).kind(), LayerErrorKind::Retryable);
}
