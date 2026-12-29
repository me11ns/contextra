use super::pread_aligned_exact;

#[test]
fn b546_direct_read_handles_eintr_and_partial_aligned_reads() {
    let align = 4096usize;
    let mut buf = vec![0u8; align * 2];
    let mut step = 0usize;
    let res = pread_aligned_exact(0, align * 2, align, &mut buf, |off, dst| {
        step += 1;
        match step {
            1 => Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "EINTR",
            )),
            2 => {
                assert_eq!(off, 0);
                dst.iter_mut().take(align).for_each(|b| *b = 0xAA);
                Ok(align)
            }
            3 => {
                assert_eq!(off, align as u64);
                dst.iter_mut().take(align).for_each(|b| *b = 0xBB);
                Ok(align)
            }
            _ => Ok(0),
        }
    });
    assert!(res.is_ok(), "EINTR + Teil-Reads müssen gelingen: {res:?}");
    assert!(buf
        .get(..align)
        .is_some_and(|s| s.iter().all(|&b| b == 0xAA)));
    assert!(buf
        .get(align..align * 2)
        .is_some_and(|s| s.iter().all(|&b| b == 0xBB)));

    // Echtes EOF vor `need` muss weiter UnexpectedEof liefern.
    let mut eof_buf = vec![0u8; align * 2];
    let eof_res = pread_aligned_exact(0, align * 2, align, &mut eof_buf, |_off, _dst| Ok(0));
    assert!(matches!(
        eof_res,
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof
    ));
}
