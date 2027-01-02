// STAND: 2026-11-08T00:00:00Z
// ZWECK: Low-level POSIX syscall wrappers (Ring 0 / SPEC §10.1)
// INVARIANTEN: Zero panic; typed error propagation; bounds checked descriptors; safe wrappers over libc syscalls
// SIEHE AUCH: docs/SPEC.md §7.7, §10.1

//! # Modul: POSIX-Systemaufrufe (`posix`)
//!
//! Dieses Modul kapselt grundlegende POSIX-Systemaufrufe (Syscalls) für das Prozess-Ressourcenlimits
//! und freien Speicherplatz.
//!
//! ## Ring-Zugehörigkeit und Zweck
//! - **Ring 0 (Kern / Unsafe-Insel):** FFI-Aufrufe (Schnittstelle zum Betriebssystem) für
//!   Prozessgrenzen: FD-Limit (`ensure_fd_limit`, `set_fd_limit`), damit LSM-Speicher und
//!   Vektorindex nicht an `EMFILE` scheitern, freier Platz ([`available_space`]),
//!   Hardlink-Anzahl ([`hard_link_count`]), effektive Benutzer-ID ([`effective_uid`]) sowie
//!   nicht-blockierendes Öffnen ohne Symlink-Verfolgung ([`open_readonly_nofollow_nonblock`]).

use std::path::{Path, PathBuf};

// ANCHOR[contextra-sys:POSIX-ENSURE-FD-001]
/// Stellt sicher, dass das weiche Limit für offene Dateideskriptoren (`RLIMIT_NOFILE`) mindestens
/// `min_fds` beträgt. Hebt es höchstens bis zum harten Limit an; `false`, wenn das nicht reicht.
// `rlim_t` ist je nach Ziel `u64`; nur dort ist die geprüfte Umwandlung wirkungslos.
#[allow(
    irrefutable_let_patterns,
    clippy::useless_conversion,
    clippy::unnecessary_fallible_conversions
)]
pub fn ensure_fd_limit(min_fds: u64) -> bool {
    #[cfg(unix)]
    {
        // Auf 32-Bit-Zielen wäre ein gekürzter Wert ein anderer, kleinerer.
        let Ok(wanted) = libc::rlim_t::try_from(min_fds) else {
            return false;
        };
        let Some(mut limit) = nofile_limit() else {
            return false;
        };
        if limit.rlim_cur >= wanted {
            return true;
        }
        limit.rlim_cur = wanted.min(limit.rlim_max);
        // SAFETY: `limit` ist vollständig initialisiert und wird nur gelesen.
        let rc = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
        rc == 0 && limit.rlim_cur >= wanted
    }
    #[cfg(not(unix))]
    {
        let _ = min_fds;
        true
    }
}

#[cfg(unix)]
fn nofile_limit() -> Option<libc::rlimit> {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: `limit` ist gültiger Speicher für genau eine `rlimit`-Struktur.
    let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) };
    // SAFETY: Nach `rc == 0` hat `getrlimit` die Struktur vollständig geschrieben.
    (rc == 0).then(|| unsafe { limit.assume_init() })
}

// ANCHOR[contextra-sys:POSIX-SET-FD-001]
/// Setzt das weiche und harte Dateideskriptorlimit (`RLIMIT_NOFILE`) des aktuellen Prozesses exakt auf `limit`.
// `rlim_t` ist je nach Ziel `u64`; nur dort ist die geprüfte Umwandlung wirkungslos.
#[allow(
    irrefutable_let_patterns,
    clippy::useless_conversion,
    clippy::unnecessary_fallible_conversions
)]
pub fn set_fd_limit(limit: u64) -> bool {
    #[cfg(unix)]
    {
        let Ok(wert) = libc::rlim_t::try_from(limit) else {
            return false;
        };
        let rlim = libc::rlimit {
            rlim_cur: wert,
            rlim_max: wert,
        };
        // SAFETY: `rlim` ist eine vollständig initialisierte C-Struktur auf dem Stack. `setrlimit` liest diese sicher ein.
        let res = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) };
        res == 0
    }
    #[cfg(not(unix))]
    {
        let _ = limit;
        true
    }
}

/// Ermittelt den für unprivilegierte Prozesse verfügbaren freien Speicherplatz (in Bytes)
/// auf dem Dateisystem, das `path` (bzw. dessen existierendes Elternverzeichnis) enthält.
pub fn available_space(path: &Path) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::mem::MaybeUninit;
        use std::os::unix::ffi::OsStrExt;

        let probe = crate::probe::nearest_existing(path);
        let path_c = CString::new(probe.as_os_str().as_bytes())
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string()))?;

        let mut stat = MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path_c` ist ein gültiger nullterminierter C-String, `stat` ein gültiger Zeiger auf `libc::statvfs`.
        let rc = unsafe { libc::statvfs(path_c.as_ptr(), stat.as_mut_ptr()) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `statvfs` war erfolgreich (rc == 0) und hat die Struktur initialisiert.
        let stat = unsafe { stat.assume_init() };
        #[allow(clippy::unnecessary_cast)]
        let frsize = if stat.f_frsize > 0 {
            stat.f_frsize as u64
        } else {
            stat.f_bsize as u64
        };
        #[allow(clippy::unnecessary_cast)]
        Ok((stat.f_bavail as u64).saturating_mul(frsize))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let mut probe = crate::probe::nearest_existing(path);
        // Die API verlangt ein Verzeichnis.
        if probe.is_file() {
            probe = probe
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
        }
        let wide: Vec<u16> = probe.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut available = 0u64;
        // SAFETY: `wide` ist nullterminiert, `available` ein gültiger Zeiger; die übrigen
        // Ausgaben sind optional und Null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(available)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Anzahl der Namen (Hardlinks) der Datei unter `path`; Symlinks werden verfolgt.
///
/// Unter Windows nennt `std` die Zahl nicht (`number_of_links` ist instabil), deshalb liegt die
/// Abfrage hier: Ohne sie bliebe ein zweiter Name gelöschter Daten unbemerkt.
///
/// # Errors
/// Fehler des Betriebssystems, auch `NotFound`; auf anderen Plattformen
/// [`std::io::ErrorKind::Unsupported`].
pub fn hard_link_count(path: &Path) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).map(|m| m.nlink())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };

        // Ohne Zugriffsrechte: Die Abfrage braucht keine und kollidiert so mit keiner Freigabe.
        let file = std::fs::OpenOptions::new().access_mode(0).open(path)?;
        // SAFETY: `BY_HANDLE_FILE_INFORMATION` besteht nur aus Ganzzahlen; Nullen sind gültig.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: Das Handle gehört `file` und ist für die Dauer des Aufrufs offen; `info` ist
        // exklusiver Speicher genau dieser Struktur.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(u64::from(info.nNumberOfLinks))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// Effektive Benutzer-ID (`geteuid`) des aktuellen Prozesses (`B-221`).
///
/// # Errors
/// [`std::io::ErrorKind::Unsupported`] auf Nicht-Unix-Plattformen; [`std::io::ErrorKind::InvalidData`],
/// falls die plattformspezifische `uid_t` nicht in `u32` passt.
pub fn effective_uid() -> std::io::Result<u32> {
    #[cfg(unix)]
    {
        // SAFETY: `libc::geteuid` ist ein nebenwirkungsfreier POSIX-Systemaufruf ohne
        // Zeigerargumente, der stets die effektive Benutzer-ID des Prozesses liefert.
        let uid = unsafe { libc::geteuid() };
        #[allow(clippy::useless_conversion, clippy::unnecessary_fallible_conversions)]
        u32::try_from(uid).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "effektive UID passt nicht in u32",
            )
        })
    }
    #[cfg(not(unix))]
    {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "effective_uid nur unter Unix unterstützt",
        ))
    }
}

/// Fehler beim nicht-blockierenden Öffnen ohne Symlink-Verfolgung (`B-221`).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OpenNoFollowError {
    /// Der Pfad endet auf einem symbolischen Link oder enthält eine Symlink-Schleife (`ELOOP`).
    #[error("Pfad ist ein symbolischer Link: {path}")]
    Symlink {
        /// Angefragter Pfad.
        path: PathBuf,
    },
    /// Ein sonstiger Betriebssystemfehler beim Öffnen (einschließlich `Unsupported` außerhalb Unix).
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<OpenNoFollowError> for std::io::Error {
    fn from(err: OpenNoFollowError) -> Self {
        match err {
            OpenNoFollowError::Symlink { path } => std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("Pfad ist ein symbolischer Link: {}", path.display()),
            ),
            OpenNoFollowError::Io(io_err) => io_err,
        }
    }
}

#[cfg(unix)]
fn is_nofollow_symlink_errno(errno: i32) -> bool {
    #[cfg(target_os = "freebsd")]
    if errno == libc::EMLINK {
        return true;
    }
    #[cfg(target_os = "netbsd")]
    if errno == libc::EFTYPE {
        return true;
    }
    errno == libc::ELOOP
}

/// Öffnet `path` nur lesend ohne Blockieren (`O_NONBLOCK`), mit `O_CLOEXEC` und ohne einem
/// symbolischen Link als letzter Pfadkomponente zu folgen (`O_NOFOLLOW`) (`B-221`).
///
/// Typ (z. B. reguläre Datei statt FIFO), Zugriffsrechte und Eigentümer prüft der Aufrufer
/// anschließend am geöffneten Dateideskriptor.
///
/// # Errors
/// - [`OpenNoFollowError::Symlink`], wenn `path` ein symbolischer Link ist oder eine
///   Symlink-Schleife enthält.
/// - [`OpenNoFollowError::Io`] für alle übrigen Betriebssystemfehler.
#[cfg(unix)]
pub fn open_readonly_nofollow_nonblock(
    path: &Path,
) -> std::result::Result<std::fs::File, OpenNoFollowError> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => Ok(file),
        Err(err) if err.raw_os_error().is_some_and(is_nofollow_symlink_errno) => {
            Err(OpenNoFollowError::Symlink {
                path: path.to_path_buf(),
            })
        }
        Err(err) => Err(OpenNoFollowError::Io(err)),
    }
}

/// Nicht-Unix-Fallback: Öffnen mit `O_NOFOLLOW`/`O_NONBLOCK`/`O_CLOEXEC` wird nur unter Unix
/// unterstützt (`B-221`).
///
/// # Errors
/// Liefert stets [`OpenNoFollowError::Io`] mit [`std::io::ErrorKind::Unsupported`].
#[cfg(not(unix))]
pub fn open_readonly_nofollow_nonblock(
    _path: &Path,
) -> std::result::Result<std::fs::File, OpenNoFollowError> {
    Err(OpenNoFollowError::Io(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "open_readonly_nofollow_nonblock nur unter Unix unterstützt",
    )))
}

/// Läuft ein Prozess mit dieser PID? `EPERM` heißt: ja, er gehört einem anderen Benutzer.
#[cfg(target_os = "linux")]
pub(crate) fn process_is_alive(pid: u32) -> bool {
    // `0` und negative Werte würden bei `kill` Prozessgruppen ansprechen.
    let pid = match libc::pid_t::try_from(pid) {
        Ok(p) if p > 0 => p,
        _ => return false,
    };
    // SAFETY: Signal 0 stellt nichts zu, `kill` prüft nur Existenz und Berechtigung.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

// ANCHOR[contextra-sys:POSIX-TESTS-001]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "requires OS link")]
    fn hard_link_count_zaehlt_jeden_namen() {
        let dir = tempfile::tempdir().unwrap();
        let erste = dir.path().join("a");
        std::fs::write(&erste, b"x").unwrap();
        assert_eq!(hard_link_count(&erste).unwrap(), 1);
        std::fs::hard_link(&erste, dir.path().join("b")).unwrap();
        assert_eq!(hard_link_count(&erste).unwrap(), 2);
        let fehlt = hard_link_count(&dir.path().join("fehlt")).unwrap_err();
        assert_eq!(fehlt.kind(), std::io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "requires OS geteuid and filesystem")]
    fn effective_uid_entspricht_dateieigentuemer() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let pfad = dir.path().join("probe");
        std::fs::write(&pfad, b"ok").unwrap();
        let meta = std::fs::metadata(&pfad).unwrap();
        assert_eq!(effective_uid().unwrap(), meta.uid());
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "requires OS open and fcntl")]
    fn open_readonly_nofollow_nonblock_liest_datei_und_setzt_flags() {
        use std::io::Read;
        use std::os::fd::AsRawFd;

        let dir = tempfile::tempdir().unwrap();
        let pfad = dir.path().join("cred.txt");
        std::fs::write(&pfad, b"geheimnis-inhalt").unwrap();

        let mut file = open_readonly_nofollow_nonblock(&pfad).unwrap();
        let raw_fd = file.as_raw_fd();

        // SAFETY: `raw_fd` ist ein geöffneter Deskriptor von `file`; `F_GETFD` nimmt keine weiteren Argumente.
        let fd_flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
        assert!(fd_flags >= 0);
        assert_ne!(
            fd_flags & libc::FD_CLOEXEC,
            0,
            "FD_CLOEXEC muss gesetzt sein"
        );

        // SAFETY: `raw_fd` ist ein geöffneter Deskriptor von `file`; `F_GETFL` nimmt keine weiteren Argumente.
        let fl_flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFL) };
        assert!(fl_flags >= 0);
        assert_eq!(
            fl_flags & libc::O_ACCMODE,
            libc::O_RDONLY,
            "Datei muss nur lesend geöffnet sein"
        );
        assert_ne!(
            fl_flags & libc::O_NONBLOCK,
            0,
            "O_NONBLOCK muss gesetzt sein"
        );

        let mut buf = Vec::new();
        file.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"geheimnis-inhalt");
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "requires OS symlink")]
    fn open_readonly_nofollow_nonblock_lehnt_symlink_als_eigenen_fehler_ab() {
        let dir = tempfile::tempdir().unwrap();
        let ziel = dir.path().join("ziel");
        std::fs::write(&ziel, b"daten").unwrap();

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&ziel, &link).unwrap();
        let fehler = open_readonly_nofollow_nonblock(&link).unwrap_err();
        assert!(
            matches!(fehler, OpenNoFollowError::Symlink { ref path } if path == &link),
            "erwartet Symlink-Fehler, erhalten: {fehler:?}"
        );

        // Auch ein hängender Symlink muss als Symlink-Fehler (nicht NotFound) abgewiesen werden.
        let haengend = dir.path().join("haengend");
        std::os::unix::fs::symlink(dir.path().join("existiert-nicht"), &haengend).unwrap();
        let fehler = open_readonly_nofollow_nonblock(&haengend).unwrap_err();
        assert!(
            matches!(fehler, OpenNoFollowError::Symlink { ref path } if path == &haengend),
            "erwartet Symlink-Fehler bei hängendem Link, erhalten: {fehler:?}"
        );

        let fehlt = dir.path().join("fehlt");
        let fehler = open_readonly_nofollow_nonblock(&fehlt).unwrap_err();
        assert!(
            matches!(fehler, OpenNoFollowError::Io(ref e) if e.kind() == std::io::ErrorKind::NotFound),
            "erwartet NotFound, erhalten: {fehler:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(miri, ignore = "requires OS mkfifo")]
    fn open_readonly_nofollow_nonblock_blockiert_nicht_bei_fifo() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::FileTypeExt;

        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let fifo_c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: `fifo_c` ist ein gültiger nullterminierter Pfad.
        let rc = unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) };
        assert_eq!(
            rc,
            0,
            "mkfifo fehlgeschlagen: {}",
            std::io::Error::last_os_error()
        );

        // Ohne Schreiber würde ein blockierendes `open` hier hängen bleiben.
        let file = open_readonly_nofollow_nonblock(&fifo).unwrap();
        assert!(file.metadata().unwrap().file_type().is_fifo());
    }

    #[test]
    fn open_nofollow_error_wandelt_in_io_error() {
        let symlink_io: std::io::Error = OpenNoFollowError::Symlink {
            path: PathBuf::from("/tmp/link"),
        }
        .into();
        assert_eq!(symlink_io.kind(), std::io::ErrorKind::InvalidInput);

        let not_found_io: std::io::Error =
            OpenNoFollowError::Io(std::io::ErrorKind::NotFound.into()).into();
        assert_eq!(not_found_io.kind(), std::io::ErrorKind::NotFound);
    }
}
