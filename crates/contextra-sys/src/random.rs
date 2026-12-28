//! Betriebssystemgestützte kryptographisch sichere Zufallszahlenquelle (CSPRNG).
//!
//! Kapselt den direkten FFI-Zugriff auf die OS-Entropiequelle ohne zusätzliche
//! externe Abhängigkeiten (`rand` wird in Ring 1 dadurch für Schlüsselmaterial
//! überflüssig). Alle Pfade arbeiten **fail-closed**: schlägt das Betriebssystem
//! fehl, wird ein `std::io::Error` zurückgegeben, niemals auf deterministische
//! oder unsichere Ersatzquellen ausgewichen.

use std::io;

/// Füllt `dest` mit kryptographisch sicheren Zufallsbytes aus dem Betriebssystem.
///
/// - **Linux / Android:** `libc::getrandom` in einer Schleife (behandelt `EINTR`
///   und Kurzreads; 0 Bytes gelten als Fehler).
/// - **Übriges Unix:** `libc::getentropy` in Chunks von höchstens 256 Bytes.
/// - **Windows:** `BCryptGenRandom` mit `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
/// - **Sonstige Plattformen:** liefert `ErrorKind::Unsupported`.
///
/// Ein leerer Puffer (`dest.is_empty()`) liefert ohne Syscall `Ok(())`.
pub fn fill_random_bytes(dest: &mut [u8]) -> io::Result<()> {
    if dest.is_empty() {
        return Ok(());
    }
    fill_random_bytes_os(dest)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn fill_random_bytes_os(dest: &mut [u8]) -> io::Result<()> {
    let mut rest = dest;
    while !rest.is_empty() {
        // SAFETY: `rest` ist ein gültiger, exklusiv geliehener und beschreibbarer
        // Byte-Slice der Länge `rest.len()`. `getrandom` beschreibt höchstens so
        // viele Bytes und gibt bei Erfolg die tatsächlich geschriebene Anzahl zurück.
        let n = unsafe { libc::getrandom(rest.as_mut_ptr().cast::<libc::c_void>(), rest.len(), 0) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "getrandom lieferte 0 Bytes",
            ));
        }
        let written = usize::try_from(n).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "getrandom lieferte einen ungültigen Rückgabewert",
            )
        })?;
        let (_, tail) = rest.split_at_mut_checked(written).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "getrandom meldete mehr Bytes als angefordert",
            )
        })?;
        rest = tail;
    }
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn fill_random_bytes_os(dest: &mut [u8]) -> io::Result<()> {
    // POSIX `getentropy` erlaubt maximal 256 Bytes je Aufruf.
    const GETENTROPY_MAX_LEN: usize = 256;
    for chunk in dest.chunks_mut(GETENTROPY_MAX_LEN) {
        let ptr = chunk.as_mut_ptr().cast::<libc::c_void>();
        // SAFETY: `chunk` ist gültig, exklusiv geliehen und `<= 256` Bytes lang.
        // `getentropy` schreibt genau `chunk.len()` Bytes oder gibt `-1` mit `errno` zurück.
        let rc = unsafe { libc::getentropy(ptr, chunk.len()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn fill_random_bytes_os(dest: &mut [u8]) -> io::Result<()> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut std::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }

    for chunk in dest.chunks_mut(u32::MAX as usize) {
        let len = u32::try_from(chunk.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Chunk-Länge überschreitet u32::MAX für BCryptGenRandom",
            )
        })?;
        // SAFETY: `chunk` ist ein gültiger, exklusiv geliehener, beschreibbarer
        // Slice der Länge `len`. Mit `BCRYPT_USE_SYSTEM_PREFERRED_RNG` darf
        // `h_algorithm` null sein; `BCryptGenRandom` beschreibt höchstens `len` Bytes.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                chunk.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(io::Error::other(format!(
                "BCryptGenRandom fehlgeschlagen: NTSTATUS 0x{status:08x}"
            )));
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn fill_random_bytes_os(dest: &mut [u8]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!(
            "keine unterstützte OS-Entropiequelle für {} Bytes",
            dest.len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::fill_random_bytes;

    #[test]
    fn leerer_puffer_liefert_ok() {
        let mut buf = [];
        fill_random_bytes(&mut buf).unwrap();
    }

    #[test]
    fn fuellt_unterschiedliche_bloecke() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_random_bytes(&mut a).unwrap();
        fill_random_bytes(&mut b).unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);
    }

    #[test]
    fn fuellt_puffer_ueber_getentropy_grenze() {
        let mut buf = [0u8; 1024];
        fill_random_bytes(&mut buf).unwrap();
        assert!(buf.iter().any(|&b| b != 0));
    }
}
