use super::*;

#[test]
fn aligned_buffer_is_4k_aligned_and_zeroed() {
    let mut buf = AlignedBuffer::new_zeroed(5_000).unwrap();
    assert_eq!(buf.len(), 5_000);
    assert_eq!(buf.capacity(), 8_192);
    assert_eq!((buf.as_ptr() as usize) % IO_ALIGN, 0);
    assert!(buf.as_slice().iter().all(|&b| b == 0));

    buf.as_mut_slice()[0] = 0xAB;
    buf.as_mut_slice()[4_999] = 0xCD;
    assert_eq!(buf[0], 0xAB);
    assert_eq!(buf[4_999], 0xCD);
}

#[test]
fn aligned_buffer_zero_length_does_not_allocate() {
    let mut buf = AlignedBuffer::new_zeroed(0).unwrap();
    assert!(buf.is_empty());
    assert_eq!(buf.capacity(), 0);
    assert_eq!(buf.as_slice(), &[]);
    assert_eq!(buf.as_mut_slice(), &mut []);
    assert_eq!(buf.as_aligned_mut_slice(), &mut []);
}

#[test]
fn round_up_align_handles_edges_and_overflow() {
    assert_eq!(round_up_align(0), Some(0));
    assert_eq!(round_up_align(1), Some(IO_ALIGN));
    assert_eq!(round_up_align(IO_ALIGN), Some(IO_ALIGN));
    assert_eq!(round_up_align(IO_ALIGN + 1), Some(IO_ALIGN * 2));
    assert_eq!(round_up_align(usize::MAX - IO_ALIGN + 2), None);
    assert_eq!(round_up_align(usize::MAX), None);
}

#[test]
fn aligned_buffer_rejects_overflow_and_supports_deref_mut() {
    let err = AlignedBuffer::new_zeroed(usize::MAX).err().unwrap();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let mut buf = AlignedBuffer::new_zeroed(IO_ALIGN * 3 + 17).unwrap();
    assert_eq!(buf.len(), IO_ALIGN * 3 + 17);
    assert_eq!(buf.capacity(), IO_ALIGN * 4);
    assert_eq!((buf.as_ptr() as usize) % IO_ALIGN, 0);
    // DerefMut + Deref über Seitengrenzen hinweg
    buf[0] = 0x12;
    buf[IO_ALIGN] = 0x34;
    buf[IO_ALIGN * 3 + 16] = 0x56;
    assert_eq!(buf[0], 0x12);
    assert_eq!(buf[IO_ALIGN], 0x34);
    assert_eq!(buf[IO_ALIGN * 3 + 16], 0x56);
}

/// Eine Länge aus einem beschädigten Feld darf den Prozess nicht beenden.
#[test]
#[cfg_attr(miri, ignore = "Miri bricht bei Speichererschöpfung ab")]
fn abgelehnte_allokation_ist_ein_fehler() {
    let riesig = 1usize << (usize::BITS - 2);
    let fehler = AlignedBuffer::new_zeroed(riesig).err().unwrap();
    assert_eq!(fehler.kind(), io::ErrorKind::OutOfMemory);
}

#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn pread_aligned_rejects_unaligned_offset_and_handles_empty_buf() {
    let base = std::path::PathBuf::from("target/sys-direct-io-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let path = dir.path().join("edge.bin");
    std::fs::write(&path, vec![0x33u8; IO_ALIGN]).unwrap();
    let f = File::open(&path).unwrap();

    let mut buf = AlignedBuffer::new_zeroed(IO_ALIGN).unwrap();
    let err = pread_aligned(&f, 1, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    let mut empty = AlignedBuffer::new_zeroed(0).unwrap();
    assert_eq!(pread_aligned(&f, 0, &mut empty).unwrap(), 0);

    let err_off = fadvise_dontneed(&f, u64::MAX, 0).unwrap_err();
    assert_eq!(err_off.kind(), io::ErrorKind::InvalidInput);
    let err_len = fadvise_dontneed(&f, 0, u64::MAX).unwrap_err();
    assert_eq!(err_len.kind(), io::ErrorKind::InvalidInput);
}

/// Datei mit `len` Bytes, deren Inhalt vom Block abhängt; liest höchstens `kurz` Bytes je Aufruf.
#[cfg(unix)]
fn datei(len: usize, kurz: usize) -> impl FnMut(&mut [u8], u64) -> io::Result<usize> {
    move |ziel, offset| {
        let offset = usize::try_from(offset).unwrap();
        let n = ziel.len().min(kurz).min(len.saturating_sub(offset));
        for (i, b) in ziel[..n].iter_mut().enumerate() {
            *b = 1 + u8::try_from((offset + i) / IO_ALIGN).unwrap();
        }
        Ok(n)
    }
}

#[cfg(unix)]
#[test]
fn ausgerichtete_kurzlesungen_werden_fortgesetzt() {
    let mut puffer = AlignedBuffer::new_zeroed(3 * IO_ALIGN).unwrap();
    let ziel = puffer.as_aligned_mut_slice();
    let n = lies_bis_dateiende(ziel, 0, datei(3 * IO_ALIGN, IO_ALIGN)).unwrap();
    assert_eq!(n, 3 * IO_ALIGN);
    for (i, block) in ziel.chunks(IO_ALIGN).enumerate() {
        assert!(block.iter().all(|&b| usize::from(b) == i + 1));
    }
}

#[cfg(unix)]
#[test]
fn nicht_ausgerichteter_rest_ist_dateiende() {
    let mut ziel = vec![0u8; 3 * IO_ALIGN];
    let mut aufrufe = 0;
    let mut quelle = datei(IO_ALIGN + 100, usize::MAX);
    let n = lies_bis_dateiende(&mut ziel, 0, |teil, offset| {
        aufrufe += 1;
        quelle(teil, offset)
    })
    .unwrap();
    // Ein weiterer Aufruf hätte ein nicht ausgerichtetes Offset und unter `O_DIRECT` `EINVAL`.
    assert_eq!((n, aufrufe), (IO_ALIGN + 100, 1));
    assert!(ziel[n..].iter().all(|&b| b == 0));
    // Dateiende genau auf der Blockgrenze.
    let n = lies_bis_dateiende(&mut ziel, 0, datei(IO_ALIGN, usize::MAX)).unwrap();
    assert_eq!(n, IO_ALIGN);
}

#[cfg(unix)]
#[test]
fn eintr_wird_begrenzt_wiederholt() {
    let mut ziel = vec![0u8; IO_ALIGN];
    for (stoerungen, erfolg) in [(MAX_EINTR_RETRIES, true), (MAX_EINTR_RETRIES + 1, false)] {
        let mut offen = stoerungen;
        let mut quelle = datei(IO_ALIGN, usize::MAX);
        let ergebnis = lies_bis_dateiende(&mut ziel, 0, |teil, offset| {
            if offen > 0 {
                offen -= 1;
                return Err(io::ErrorKind::Interrupted.into());
            }
            quelle(teil, offset)
        });
        assert_eq!(ergebnis.is_ok(), erfolg, "{stoerungen}");
    }
    let fehler = lies_bis_dateiende(&mut ziel, 0, |_, _| Err(io::Error::other("EIO")));
    assert!(fehler.is_err());
}

#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn pread_aligned_slice_liest_in_die_mitte_des_puffers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("slice.bin");
    let mut inhalt = vec![0x11u8; IO_ALIGN];
    inhalt.resize(IO_ALIGN + 700, 0x22);
    std::fs::write(&path, &inhalt).unwrap();
    File::open(&path).unwrap().sync_all().unwrap();

    let mut puffer = AlignedBuffer::new_zeroed(4 * IO_ALIGN).unwrap();
    let gepuffert = File::open(&path).unwrap();
    for datei in std::iter::once(gepuffert).chain(open_direct_readonly(&path)) {
        puffer.as_mut_slice().fill(0xEE);
        let n = pread_aligned_slice(&datei, 0, &mut puffer, IO_ALIGN, 3 * IO_ALIGN).unwrap();
        assert_eq!(n, IO_ALIGN + 700);
        assert!(puffer[..IO_ALIGN].iter().all(|&b| b == 0xEE));
        assert_eq!(puffer[IO_ALIGN..IO_ALIGN + n], inhalt);

        for (file_offset, buf_offset, len) in [
            (1, 0, IO_ALIGN),
            (0, 512, IO_ALIGN),
            (0, 0, 100),
            (0, IO_ALIGN, 4 * IO_ALIGN),
            (0, usize::MAX - IO_ALIGN + 1, IO_ALIGN),
        ] {
            let fehler =
                pread_aligned_slice(&datei, file_offset, &mut puffer, buf_offset, len).unwrap_err();
            assert_eq!(fehler.kind(), io::ErrorKind::InvalidInput);
        }
        assert_eq!(
            pread_aligned_slice(&datei, 0, &mut puffer, 0, 0).unwrap(),
            0
        );
    }
}

#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn direct_io_and_fadvise_on_real_fs() {
    use std::io::Write;

    let base = std::path::PathBuf::from("target/sys-direct-io-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let path = dir.path().join("aligned.bin");

    let mut payload = vec![0x5Au8; IO_ALIGN * 2];
    payload[0] = 0x11;
    payload[IO_ALIGN] = 0x22;
    {
        let mut f = File::create(&path).unwrap();
        f.write_all(&payload).unwrap();
        f.sync_all().unwrap();
        fadvise_dontneed(&f, 0, payload.len() as u64).unwrap();
    }

    match open_direct_readonly(&path) {
        Ok(f) => {
            let mut buf = AlignedBuffer::new_zeroed(IO_ALIGN).unwrap();
            let n = pread_aligned(&f, IO_ALIGN as u64, &mut buf).unwrap();
            assert_eq!(n, IO_ALIGN);
            assert_eq!(buf[0], 0x22);
            assert_eq!(buf[1], 0x5A);
        }
        Err(e) => {
            // Auf Dateisystemen ohne O_DIRECT ist Unsupported der erwartete Vertrag.
            assert_eq!(
                e.kind(),
                io::ErrorKind::Unsupported,
                "unexpected open_direct_readonly error: {e}"
            );
        }
    }
}

/// Jeder Syscall-Fehler erreicht den Aufrufer; „kann das Dateisystem nicht“ ist `Unsupported`.
#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn syscall_fehler_werden_gemeldet() {
    // `procfs` kennt kein `O_DIRECT`.
    let ohne = open_direct_readonly(Path::new("/proc/version")).unwrap_err();
    assert_eq!(ohne.kind(), io::ErrorKind::Unsupported);
    let fehlt = open_direct_readonly(Path::new("/proc/fehlt")).unwrap_err();
    assert_eq!(fehlt.kind(), io::ErrorKind::NotFound);

    let (_leser, schreiber) = io::pipe().unwrap();
    let pipe = File::from(std::os::fd::OwnedFd::from(schreiber));
    let block = [1u8; 8];
    let iov = [io::IoSlice::new(&block)];
    for fehler in [
        fadvise_dontneed(&pipe, 0, 8).unwrap_err(),
        fallocate_reserve(&pipe, 0, 8).unwrap_err(),
        pwritev2_dsync(&pipe, &iov, 0).unwrap_err(),
    ] {
        assert_eq!(fehler.raw_os_error(), Some(libc::ESPIPE), "{fehler}");
    }
    // Leere Aufträge erreichen den Kernel nicht.
    fallocate_reserve(&pipe, 0, 0).unwrap();
    assert_eq!(pwritev2_dsync(&pipe, &[], 0).unwrap(), 0);
    for fehler in [
        fallocate_reserve(&pipe, u64::MAX, 1).unwrap_err(),
        fallocate_reserve(&pipe, 0, u64::MAX).unwrap_err(),
        pwritev2_dsync(&pipe, &iov, u64::MAX).unwrap_err(),
    ] {
        assert_eq!(fehler.kind(), io::ErrorKind::InvalidInput);
    }
}

#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn fallocate_reserve_and_pwritev2_work_on_real_fs() {
    use std::os::unix::fs::MetadataExt;

    let base = std::path::PathBuf::from("target/sys-direct-io-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let path = dir.path().join("reserve.bin");

    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    match fallocate_reserve(&f, 0, 1024 * 1024) {
        Ok(()) => {
            let meta = f.metadata().unwrap();
            assert_eq!(meta.len(), 1024 * 1024);
            assert!(meta.blocks() > 0);
        }
        Err(e) => {
            assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        }
    }

    let buf = [0x77u8; 512];
    let iov = [io::IoSlice::new(&buf)];
    match pwritev2_dsync(&f, &iov, 0) {
        Ok(n) => assert_eq!(n, 512),
        Err(e) => assert_eq!(e.kind(), io::ErrorKind::Unsupported),
    }
    match pwritev2_dontcache(&f, &iov, 512) {
        Ok(n) => assert_eq!(n, 512),
        Err(e) => assert_eq!(e.kind(), io::ErrorKind::Unsupported),
    }
}

#[cfg(unix)]
#[test]
fn dsync_setzt_kurze_schreibvorgaenge_auf_der_blockgrenze_fort() {
    let daten = vec![7u8; 3 * IO_ALIGN];
    let mut aufrufe = Vec::new();
    schreibe_dauerhaft(
        &daten,
        IO_ALIGN as u64,
        |teil, ab| {
            aufrufe.push((ab, teil.len()));
            Ok(IO_ALIGN + 100)
        },
        |_, _| Err(io::Error::other("kein Ersatz")),
    )
    .unwrap();
    let block = IO_ALIGN as u64;
    assert_eq!(
        aufrufe,
        [
            (block, 3 * IO_ALIGN),
            (2 * block, 2 * IO_ALIGN),
            (3 * block, IO_ALIGN)
        ]
    );
}

#[cfg(unix)]
#[test]
fn dsync_meldet_nie_erfolg_ohne_vollstaendiges_schreiben() {
    let daten = vec![7u8; 2 * IO_ALIGN];
    let kein_ersatz = |_: &[u8], _: u64| Err(io::Error::other("kein Ersatz"));
    for kurz in [0, IO_ALIGN - 1] {
        let fehler = schreibe_dauerhaft(&daten, 0, |_, _| Ok(kurz), kein_ersatz).unwrap_err();
        assert_eq!(fehler.kind(), io::ErrorKind::WriteZero, "{kurz}");
    }
    let mut erster = true;
    let fehler = schreibe_dauerhaft(
        &daten,
        0,
        |_, _| {
            if std::mem::take(&mut erster) {
                Ok(IO_ALIGN)
            } else {
                Err(io::Error::other("EIO"))
            }
        },
        kein_ersatz,
    )
    .unwrap_err();
    assert_eq!(fehler.to_string(), "EIO");
    for (offset, len) in [(1, IO_ALIGN), (0, 100)] {
        let fehler =
            schreibe_dauerhaft(&daten[..len], offset, |_, _| Ok(len), kein_ersatz).unwrap_err();
        assert_eq!(fehler.kind(), io::ErrorKind::InvalidInput);
    }
}

#[cfg(unix)]
#[test]
fn dsync_ersatz_uebernimmt_den_rest_und_seinen_fehler() {
    let daten = vec![7u8; 2 * IO_ALIGN];
    let mut erster = true;
    let fehler = schreibe_dauerhaft(
        &daten,
        0,
        |_, _| {
            if std::mem::take(&mut erster) {
                Ok(IO_ALIGN)
            } else {
                Err(io::ErrorKind::Unsupported.into())
            }
        },
        |rest, ab| {
            assert_eq!((rest.len(), ab), (IO_ALIGN, IO_ALIGN as u64));
            Err(io::Error::other("fdatasync"))
        },
    )
    .unwrap_err();
    assert_eq!(fehler.to_string(), "fdatasync");
}

#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn pwrite_dsync_aligned_schreibt_auch_mit_o_direct() {
    use std::os::unix::fs::OpenOptionsExt;

    let base = std::path::PathBuf::from("target/sys-direct-io-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let mut puffer = AlignedBuffer::new_zeroed(2 * IO_ALIGN).unwrap();
    puffer.fill(0x42);
    for (name, flags) in [("gepuffert", 0), ("direkt", libc::O_DIRECT)] {
        let pfad = dir.path().join(name);
        let geoeffnet = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .custom_flags(flags)
            .open(&pfad);
        let datei = match geoeffnet {
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) && flags != 0 => continue,
            sonst => sonst.unwrap(),
        };
        pwrite_dsync_aligned(&datei, IO_ALIGN as u64, &puffer).unwrap();
        let inhalt = std::fs::read(&pfad).unwrap();
        assert_eq!(inhalt.len(), 3 * IO_ALIGN);
        assert_eq!(inhalt[IO_ALIGN..], puffer[..]);
    }
    let (_leser, schreiber) = io::pipe().unwrap();
    let pipe = File::from(std::os::fd::OwnedFd::from(schreiber));
    let fehler = pwrite_dsync_aligned(&pipe, 0, &puffer).unwrap_err();
    assert_eq!(fehler.raw_os_error(), Some(libc::ESPIPE));
}

#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore)]
#[test]
fn preallocate_verlaengert_mit_nullen_und_schont_vorhandene_daten() {
    let dir = tempfile::tempdir().unwrap();
    let pfad = dir.path().join("segment");
    std::fs::write(&pfad, [9u8; 100]).unwrap();
    let datei = std::fs::OpenOptions::new().write(true).open(&pfad).unwrap();

    let fehler = preallocate(&datei, 99, 4_096).unwrap_err();
    assert_eq!(fehler.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(
        preallocate(&datei, 100, 0).unwrap(),
        Preallocation::Reserved
    );
    assert_eq!(std::fs::read(&pfad).unwrap(), [9u8; 100]);

    match preallocate(&datei, 100, 64 * 1024) {
        Ok(_) => {
            let inhalt = std::fs::read(&pfad).unwrap();
            assert_eq!(inhalt.len(), 100 + 64 * 1024);
            assert_eq!(inhalt[..100], [9u8; 100]);
            assert!(inhalt[100..].iter().all(|&b| b == 0));
        }
        Err(e) => assert_eq!(e.kind(), io::ErrorKind::Unsupported),
    }
}
