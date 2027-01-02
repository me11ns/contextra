//! Ausgerichtete Puffer (`O_DIRECT`) und Seiten-Cache-Hinweise (`posix_fadvise`) (`SPEC §5.7`, `B-201`).
//!
//! Kapselt 4-KiB-ausgerichtete Heap-Puffer ([`AlignedBuffer`]), `O_DIRECT`-Nur-Lese-Zugriffe
//! sowie `POSIX_FADV_DONTNEED` in sicheren Rust-Schnittstellen.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::fs::File;
use std::io;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::ptr::NonNull;

/// Geforderte Ausrichtung für `O_DIRECT`-Puffer und -Offsets (`SPEC Anhang A: IO_ALIGN`).
pub const IO_ALIGN: usize = 4_096;

/// Heap-Puffer mit fester [`IO_ALIGN`]-Ausrichtung (4 KiB) für `O_DIRECT`-Operationen.
///
/// Die tatsächliche Allokation wird auf das nächste Vielfache von [`IO_ALIGN`] aufgerundet,
/// damit der Puffer stets blockausgerichtet an den Kernel übergeben werden kann.
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

// SAFETY: `AlignedBuffer` besitzt exklusiven Heap-Speicher ohne Thread-Bindung.
unsafe impl Send for AlignedBuffer {}
// SAFETY: Unveränderliche Referenzen (`&AlignedBuffer`) gewähren nur gemeinsamen Lesezugriff.
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    /// Legt einen genullten, [`IO_ALIGN`]-ausgerichteten Puffer mit `len` Nutzbytes an.
    ///
    /// Bei `len == 0` erfolgt keine Heap-Allokation; der Zeiger wird dann nie herausgegeben.
    ///
    /// # Errors
    /// [`io::ErrorKind::InvalidInput`], wenn `len` beim Aufrunden auf [`IO_ALIGN`] überläuft;
    /// [`io::ErrorKind::OutOfMemory`], wenn der Allokator ablehnt. Kein Abbruch: `len` kann aus
    /// einem beschädigten Längenfeld auf der Platte stammen.
    pub fn new_zeroed(len: usize) -> io::Result<Self> {
        if len == 0 {
            let layout = Layout::from_size_align(0, IO_ALIGN)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            // `dangling` ist nicht 4-KiB-ausgerichtet: Alle Zugriffe liefern bei Länge 0 eine
            // eigene leere Slice, und `Drop` gibt nichts frei.
            let ptr = NonNull::dangling();
            return Ok(Self {
                ptr,
                len: 0,
                layout,
            });
        }

        let aligned_cap = round_up_align(len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "AlignedBuffer length overflow")
        })?;
        let layout = Layout::from_size_align(aligned_cap, IO_ALIGN)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;

        // SAFETY: `layout.size() > 0` und `layout.align() == IO_ALIGN` (Zweierpotenz).
        let raw = unsafe { alloc_zeroed(layout) };
        let Some(ptr) = NonNull::new(raw) else {
            return Err(io::ErrorKind::OutOfMemory.into());
        };
        Ok(Self { ptr, len, layout })
    }

    /// Nutzlänge in Bytes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Prüft, ob der Puffer leer ist.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Tatsächlich allozierte, auf [`IO_ALIGN`] aufgerundete Kapazität in Bytes.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.layout.size()
    }

    /// Unveränderlicher Zugriff auf den Nutzbereich.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: `self.ptr` zeigt auf `self.layout.size() >= self.len` initialisierte Bytes,
        // deren Lebensdauer an `&self` gebunden ist.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    /// Veränderlicher Zugriff auf den Nutzbereich.
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: `self.ptr` ist exklusiv im Besitz von `self` und zeigt auf
        // `self.layout.size() >= self.len` initialisierte Bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    /// Veränderlicher Zugriff auf die volle, [`IO_ALIGN`]-ausgerichtete Kapazität.
    #[must_use]
    pub fn as_aligned_mut_slice(&mut self) -> &mut [u8] {
        let cap = self.layout.size();
        if cap == 0 {
            return &mut [];
        }
        // SAFETY: `self.ptr` ist exklusiv im Besitz von `self` und wurde mit `alloc_zeroed`
        // über `cap` Bytes vollständig initialisiert.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), cap) }
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl DerefMut for AlignedBuffer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut_slice()
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        if self.layout.size() > 0 {
            // SAFETY: `self.ptr` wurde mit genau `self.layout` über `alloc_zeroed` alloziert
            // und wird in `Drop` genau einmal freigegeben.
            unsafe {
                dealloc(self.ptr.as_ptr(), self.layout);
            }
        }
    }
}

/// Rundet `len` auf das nächste Vielfache von [`IO_ALIGN`] auf (`None` bei Überlauf).
#[must_use]
pub const fn round_up_align(len: usize) -> Option<usize> {
    let rem = len % IO_ALIGN;
    if rem == 0 {
        Some(len)
    } else {
        len.checked_add(IO_ALIGN - rem)
    }
}

/// Öffnet eine Datei nur lesend mit `O_DIRECT` (Linux).
///
/// Lehnt das Dateisystem `O_DIRECT` mit `EINVAL` ab, wird ein Fehler mit
/// [`io::ErrorKind::Unsupported`] zurückgegeben.
///
/// Ein `Ok` beweist nicht, dass am Page Cache vorbei gelesen wird: `tmpfs` nimmt `O_DIRECT` seit
/// Linux 6.6 an, `ext4` mit `data=journal` ebenso, und beide lesen trotzdem gepuffert. Den
/// Nachweis führt [`KernelCapabilities::probe`](crate::capabilities::KernelCapabilities::probe)
/// (`dio_supported`).
#[cfg(target_os = "linux")]
pub fn open_direct_readonly(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)
    {
        Ok(file) => Ok(file),
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => {
            Err(io::Error::new(io::ErrorKind::Unsupported, e))
        }
        Err(e) => Err(e),
    }
}

/// Öffnet eine Datei nur lesend mit `O_DIRECT` (auf Nicht-Linux-Plattformen nicht unterstützt).
#[cfg(not(target_os = "linux"))]
pub fn open_direct_readonly(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "O_DIRECT nur unter Linux unterstützt",
    ))
}

/// Liest an einem [`IO_ALIGN`]-ausgerichteten `offset` in die volle ausgerichtete Kapazität von
/// `buf`; Kurzlesungen und `EINTR` wie bei [`pread_aligned_slice`].
///
/// # Errors
/// Siehe [`pread_aligned_slice`].
pub fn pread_aligned(file: &File, offset: u64, buf: &mut AlignedBuffer) -> io::Result<usize> {
    let kapazitaet = buf.capacity();
    pread_aligned_slice(file, offset, buf, 0, kapazitaet)
}

/// Obergrenze der Wiederholungen nach `EINTR` in Folge (`SPEC Anhang A: MAX_EINTR_RETRIES`).
#[cfg(unix)]
const MAX_EINTR_RETRIES: u32 = 16;

/// Führt `aufruf` aus und wiederholt ihn nach `EINTR` höchstens [`MAX_EINTR_RETRIES`]-mal.
#[cfg(unix)]
fn mit_eintr_grenze<T>(mut aufruf: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..MAX_EINTR_RETRIES {
        match aufruf() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            sonst => return sonst,
        }
    }
    aufruf()
}

/// Liest `[file_offset, file_offset + len)` in `buf[buf_offset .. buf_offset + len]`, ohne
/// Speicher anzulegen.
///
/// `file_offset`, `buf_offset` und `len` müssen Vielfache von [`IO_ALIGN`] sein, und der Bereich
/// muss in [`AlignedBuffer::capacity`] liegen. Damit bleibt jeder Teilzugriff für `O_DIRECT`
/// ausgerichtet. Ausgerichtete Kurzlesungen werden fortgesetzt, `EINTR` höchstens 16-mal in
/// Folge wiederholt.
///
/// Gibt die gelesenen Bytes zurück. Weniger als `len` heißt Dateiende: Mit `O_DIRECT` endet eine
/// Lesung nur dort auf einem nicht ausgerichteten Rest. Der Puffer dahinter bleibt unverändert.
///
/// # Errors
/// [`io::ErrorKind::InvalidInput`] bei verletzter Ausrichtung oder einem Bereich außerhalb des
/// Puffers, sonst der Fehler des Betriebssystems.
#[cfg(unix)]
pub fn pread_aligned_slice(
    file: &File,
    file_offset: u64,
    buf: &mut AlignedBuffer,
    buf_offset: usize,
    len: usize,
) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;

    let ungueltig = |grund| io::Error::new(io::ErrorKind::InvalidInput, grund);
    if file_offset % (IO_ALIGN as u64) != 0 || buf_offset % IO_ALIGN != 0 || len % IO_ALIGN != 0 {
        return Err(ungueltig(
            "pread_aligned_slice erfordert 4-KiB-ausgerichtete Offsets und Längen",
        ));
    }
    let ziel = buf_offset
        .checked_add(len)
        .and_then(|ende| buf.as_aligned_mut_slice().get_mut(buf_offset..ende))
        .ok_or_else(|| ungueltig("pread_aligned_slice: Bereich außerhalb des Puffers"))?;
    lies_bis_dateiende(ziel, file_offset, |teil, offset| file.read_at(teil, offset))
}

/// Fallback auf Plattformen ohne `pread`.
#[cfg(not(unix))]
pub fn pread_aligned_slice(
    _file: &File,
    _file_offset: u64,
    _buf: &mut AlignedBuffer,
    _buf_offset: usize,
    _len: usize,
) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pread_aligned_slice nur unter Unix unterstützt",
    ))
}

/// Füllt `ziel` ab `offset` über `read_at` bis zum Dateiende.
#[cfg(unix)]
fn lies_bis_dateiende(
    ziel: &mut [u8],
    offset: u64,
    mut read_at: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
) -> io::Result<usize> {
    let mut gelesen = 0usize;
    while let Some(rest) = ziel.get_mut(gelesen..).filter(|rest| !rest.is_empty()) {
        let ab = offset
            .checked_add(gelesen as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        let n = mit_eintr_grenze(|| read_at(rest, ab))?;
        gelesen = gelesen.saturating_add(n);
        if n == 0 || n % IO_ALIGN != 0 {
            break;
        }
    }
    Ok(gelesen)
}

/// Meldet dem Kernel (`POSIX_FADV_DONTNEED`), dass Seiten im Bereich `[offset, offset + len)`
/// nach dem Versiegeln aus dem Page Cache verdrängt werden dürfen.
///
/// `len == 0` heißt nach POSIX „bis zum Dateiende“. Noch nicht zurückgeschriebene Seiten bleiben
/// im Cache; wer sie loswerden will, synchronisiert vorher.
#[cfg(target_os = "linux")]
pub fn fadvise_dontneed(file: &File, offset: u64, len: u64) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    let off = libc::off_t::try_from(offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
    let length = libc::off_t::try_from(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "len overflow"))?;
    let rc = {
        // SAFETY: `file.as_raw_fd()` ist ein gültiger, geöffneter Dateideskriptor für die Dauer des Aufrufs.
        unsafe { libc::posix_fadvise(file.as_raw_fd(), off, length, libc::POSIX_FADV_DONTNEED) }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(rc))
    }
}

/// No-op auf Nicht-Linux-Plattformen.
#[cfg(not(target_os = "linux"))]
pub fn fadvise_dontneed(_file: &File, _offset: u64, _len: u64) -> io::Result<()> {
    Ok(())
}

/// Reserviert physischen Speicherplatz für `[offset, offset + len)` via `fallocate(0)` (`B-205`, `B-540`).
///
/// Ermöglicht < 5 ms Startzeit für `EraseReserve::fill()` statt synchroner 128-MiB-Nullung.
/// Liefert `Unsupported`, falls das Dateisystem `fallocate` nicht unterstützt (`EOPNOTSUPP`/`ENOSYS`).
#[cfg(target_os = "linux")]
pub fn fallocate_reserve(file: &File, offset: u64, len: u64) -> io::Result<()> {
    fallocate_mode(file, 0, offset, len)
}

/// Belegt `[offset, offset + len)` mit geschriebenen Nullblöcken
/// (`FALLOC_FL_WRITE_ZEROES`, Linux ab 6.17): Spätere Schreibzugriffe ändern keine Extents mehr.
///
/// Liefert `Unsupported`, wenn Kernel, Dateisystem oder Gerät das nicht können.
#[cfg(target_os = "linux")]
pub fn fallocate_write_zeroes(file: &File, offset: u64, len: u64) -> io::Result<()> {
    /// `linux/falloc.h`; fehlt in `libc`.
    const FALLOC_FL_WRITE_ZEROES: libc::c_int = 0x80;
    fallocate_mode(file, FALLOC_FL_WRITE_ZEROES, offset, len)
}

/// Fallback auf Nicht-Linux-Plattformen.
#[cfg(not(target_os = "linux"))]
pub fn fallocate_write_zeroes(_file: &File, _offset: u64, _len: u64) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "fallocate_write_zeroes is only supported on Linux",
    ))
}

#[cfg(target_os = "linux")]
fn fallocate_mode(file: &File, mode: libc::c_int, offset: u64, len: u64) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    if len == 0 {
        return Ok(());
    }
    let off = libc::off_t::try_from(offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
    let length = libc::off_t::try_from(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "len overflow"))?;
    mit_eintr_grenze(|| {
        // SAFETY: `file.as_raw_fd()` ist ein gültiger, geöffneter Dateideskriptor für die Dauer des Aufrufs.
        let rc = unsafe { libc::fallocate(file.as_raw_fd(), mode, off, length) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    })
    .map_err(|err| {
        if matches!(err.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOSYS)) {
            io::Error::new(io::ErrorKind::Unsupported, err)
        } else {
            err
        }
    })
}

/// Fallback auf Nicht-Linux-Plattformen.
#[cfg(not(target_os = "linux"))]
pub fn fallocate_reserve(_file: &File, _offset: u64, _len: u64) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "fallocate_reserve is only supported on Linux",
    ))
}

#[cfg(target_os = "linux")]
fn pwritev2_flags(
    file: &File,
    iovs: &[io::IoSlice<'_>],
    offset: u64,
    flags: libc::c_int,
) -> io::Result<usize> {
    use std::os::unix::io::AsRawFd;

    if iovs.is_empty() {
        return Ok(0);
    }
    let off = libc::off_t::try_from(offset)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
    let iovcnt = libc::c_int::try_from(iovs.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "iovec count overflow"))?;
    mit_eintr_grenze(|| {
        // SAFETY: `file.as_raw_fd()` ist gültig und `iovs` zeigt auf `iovcnt` gültige
        // `IoSlice`-Einträge (ABI-kompatibel zu `libc::iovec`); der Kernel liest nur.
        let n = unsafe {
            libc::pwritev2(
                file.as_raw_fd(),
                iovs.as_ptr().cast::<libc::iovec>(),
                iovcnt,
                off,
                flags,
            )
        };
        // Negativ ist genau der Fehlerfall -1.
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    })
    .map_err(|err| {
        if matches!(
            err.raw_os_error(),
            Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL)
        ) {
            io::Error::new(io::ErrorKind::Unsupported, err)
        } else {
            err
        }
    })
}

/// Positional-Vectored-Write mit `RWF_DSYNC` (`B-205`, für `O_DIRECT | RWF_DSYNC` Log-Writes).
#[cfg(target_os = "linux")]
pub fn pwritev2_dsync(file: &File, iovs: &[io::IoSlice<'_>], offset: u64) -> io::Result<usize> {
    pwritev2_flags(file, iovs, offset, libc::RWF_DSYNC)
}

/// Fallback auf Nicht-Linux-Plattformen.
#[cfg(not(target_os = "linux"))]
pub fn pwritev2_dsync(_file: &File, _iovs: &[io::IoSlice<'_>], _offset: u64) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pwritev2_dsync is only supported on Linux",
    ))
}

/// Positional-Vectored-Write mit Linux-6.14-`RWF_DONTCACHE` (`0x80`) für Streaming/Compaction (`B-205`).
///
/// Liefert `Unsupported` auf älteren Kerneln ohne `RWF_DONTCACHE`.
#[cfg(target_os = "linux")]
pub fn pwritev2_dontcache(file: &File, iovs: &[io::IoSlice<'_>], offset: u64) -> io::Result<usize> {
    const LINUX_RWF_DONTCACHE: libc::c_int = 0x0000_0080;
    pwritev2_flags(file, iovs, offset, LINUX_RWF_DONTCACHE)
}

/// Fallback auf Nicht-Linux-Plattformen.
#[cfg(not(target_os = "linux"))]
pub fn pwritev2_dontcache(
    _file: &File,
    _iovs: &[io::IoSlice<'_>],
    _offset: u64,
) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pwritev2_dontcache is only supported on Linux",
    ))
}

/// Schreibt `buf` ganz an `offset` und kehrt erst zurück, wenn die Daten dauerhaft sind (`B-204`).
///
/// Nutzt `RWF_DSYNC` und setzt kurze Schreibvorgänge auf der letzten Blockgrenze fort. Kennt der
/// Kernel das Flag nicht, folgt auf ein positioniertes Schreiben ein `fdatasync`. Bei Dateien mit
/// `O_APPEND` ignoriert Linux das Offset.
///
/// `offset` und `buf.len()` müssen Vielfache von [`IO_ALIGN`] sein. Damit taugt der Aufruf auch
/// für `O_DIRECT`-Handles.
///
/// # Errors
/// [`io::ErrorKind::InvalidInput`] bei verletzter Ausrichtung, [`io::ErrorKind::WriteZero`], wenn
/// ein Aufruf keinen ganzen Block schreibt, sonst der Fehler des Betriebssystems. Nach einem
/// Fehler ist der Zustand des Bereichs ungewiss; der Aufrufer darf auf demselben Handle nicht
/// erneut synchronisieren (fsyncgate).
#[cfg(unix)]
pub fn pwrite_dsync_aligned(file: &File, offset: u64, buf: &AlignedBuffer) -> io::Result<()> {
    use std::os::unix::fs::FileExt;

    schreibe_dauerhaft(
        buf,
        offset,
        |teil, ab| pwritev2_dsync(file, &[io::IoSlice::new(teil)], ab),
        |daten, ab| {
            file.write_all_at(daten, ab)?;
            crate::durability::durable_flush_file(file, false)
        },
    )
}

/// Fallback auf Plattformen ohne `pwrite`.
#[cfg(not(unix))]
pub fn pwrite_dsync_aligned(_file: &File, _offset: u64, _buf: &AlignedBuffer) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pwrite_dsync_aligned nur unter Unix unterstützt",
    ))
}

/// Schreibschleife von [`pwrite_dsync_aligned`]; `dsync` darf kurz schreiben, `ersatz` übernimmt
/// den Rest, wenn `dsync` [`io::ErrorKind::Unsupported`] meldet.
#[cfg(unix)]
fn schreibe_dauerhaft(
    daten: &[u8],
    offset: u64,
    mut dsync: impl FnMut(&[u8], u64) -> io::Result<usize>,
    ersatz: impl FnOnce(&[u8], u64) -> io::Result<()>,
) -> io::Result<()> {
    let ungueltig = |grund| io::Error::new(io::ErrorKind::InvalidInput, grund);
    if offset % (IO_ALIGN as u64) != 0 || daten.len() % IO_ALIGN != 0 {
        return Err(ungueltig(
            "pwrite_dsync_aligned erfordert 4-KiB-ausgerichtetes Offset und Länge",
        ));
    }
    let mut geschrieben = 0usize;
    while let Some(rest) = daten.get(geschrieben..).filter(|rest| !rest.is_empty()) {
        let ab = offset
            .checked_add(geschrieben as u64)
            .ok_or_else(|| ungueltig("offset overflow"))?;
        match dsync(rest, ab) {
            Ok(n) => {
                // Ein angebrochener Block wird wiederholt, damit Offset und Länge ausgerichtet
                // bleiben; der Folgeaufruf meldet dann auch die Ursache (etwa `ENOSPC`).
                let ganz = n.min(rest.len()) / IO_ALIGN * IO_ALIGN;
                if ganz == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                geschrieben = geschrieben.saturating_add(ganz);
            }
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return ersatz(rest, ab),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Art der Blöcke, die [`preallocate`] belegt hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preallocation {
    /// Geschriebene Nullblöcke: Spätere Schreibzugriffe ändern keine Extents mehr.
    Zeroed,
    /// Nur reservierter Platz (unbeschriebene Extents): Der erste Schreibzugriff ändert noch
    /// Metadaten. Wer das vermeiden will, schreibt den Bereich selbst mit Nullen.
    Reserved,
}

/// Belegt `[offset, offset + len)` hinter dem Dateiende, möglichst mit geschriebenen Nullblöcken
/// (`B-204`).
///
/// Die neue Länge wird erst mit einem `fsync`/`fdatasync` des Aufrufers dauerhaft. Der Aufrufer
/// muss der einzige Schreiber der Datei sein.
///
/// # Errors
/// [`io::ErrorKind::InvalidInput`], wenn `offset` vor dem Dateiende liegt (Nullen würden Daten
/// überschreiben); [`io::ErrorKind::Unsupported`], wenn Plattform oder Dateisystem nichts
/// vorbelegen können; sonst der Fehler des Betriebssystems, etwa `ENOSPC`.
pub fn preallocate(file: &File, offset: u64, len: u64) -> io::Result<Preallocation> {
    if offset < file.metadata()?.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "preallocate nur hinter dem Dateiende",
        ));
    }
    if len == 0 {
        return Ok(Preallocation::Reserved);
    }
    match fallocate_write_zeroes(file, offset, len) {
        Ok(()) => Ok(Preallocation::Zeroed),
        // Alter Kernel (`EOPNOTSUPP`, `EINVAL`) oder Seccomp-Filter (`EPERM`).
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::PermissionDenied
            ) =>
        {
            fallocate_reserve(file, offset, len).map(|()| Preallocation::Reserved)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
#[path = "direct_io_tests.rs"]
mod tests;
