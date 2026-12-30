//! Ausführung: je Aufruf eigene Engine, eigener Store, eigene Instanz.
//!
//! Die eigene Engine ist nötig, weil der Epochenzähler zum Unterbrechen engine-weit gilt: Mit
//! geteilter Engine bräche der Ablauf eines Aufrufs auch alle anderen ab.

use std::sync::{mpsc, Arc};
use std::time::Duration;

use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};
use wasmtime::{
    Caller, Config, Engine, Extern, Linker, Memory, Module, ResourceLimiter, Store, Trap,
};

use crate::{SandboxConfig, SandboxError, MAX_TABLE_ELEMENTS};

const IMPORT_MODULE: &str = "contextra";
const IMPORTS: [&str; 3] = ["input_len", "input_read", "output_write"];
const MAX_STACK: usize = 512 * 1024;

/// Ergebnis einer erfolgreichen Ausführung.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    pub output: Vec<u8>,
    pub fuel_consumed: u64,
}

/// Führt WASM-Module innerhalb der Grenzen einer [`SandboxConfig`] aus.
#[derive(Debug)]
pub struct Sandbox {
    config: SandboxConfig,
    slots: Arc<Semaphore>,
}

struct State {
    input: Vec<u8>,
    output: Vec<u8>,
    max_output: usize,
    max_memory: usize,
}

/// Unterbricht den Gast, sobald der Aufrufer nicht mehr wartet (Zeitablauf oder verworfenes Future).
struct InterruptOnDrop(Engine);

impl Drop for InterruptOnDrop {
    fn drop(&mut self) {
        self.0.increment_epoch();
    }
}

impl Sandbox {
    /// # Errors
    /// [`SandboxError::InvalidConfig`] bei unzulässigen Grenzen.
    pub fn new(config: SandboxConfig) -> Result<Self, SandboxError> {
        config.validate()?;
        let slots = Arc::new(Semaphore::new(config.max_concurrent));
        Ok(Self { config, slots })
    }

    /// Kompiliert `module` und ruft `_start` auf einem eigenen Thread auf.
    ///
    /// Braucht weder eine Tokio-Laufzeit noch einen Zeitgeber.
    ///
    /// # Errors
    /// Jede überschrittene Grenze, jeder verbotene Import und jeder Trap; ohne Teilausgabe.
    pub async fn execute(&self, module: &[u8], input: &[u8]) -> Result<Execution, SandboxError> {
        let limits = &self.config;
        if module.len() > limits.max_module_bytes {
            return Err(SandboxError::ModuleTooLarge {
                len: module.len(),
                limit: limits.max_module_bytes,
            });
        }
        if input.len() > limits.max_input_bytes {
            return Err(SandboxError::InputTooLarge {
                len: input.len(),
                limit: limits.max_input_bytes,
            });
        }
        let slot = Arc::clone(&self.slots)
            .try_acquire_owned()
            .map_err(|_| SandboxError::Busy {
                limit: limits.max_concurrent,
            })?;

        // Store und Frist entstehen vor dem Start des Threads: Eine Unterbrechung, die vorher
        // käme, ginge sonst verloren.
        let store = new_store(limits, input)?;
        let _interrupt = InterruptOnDrop(store.engine().clone());
        let module = module.to_vec();
        let (fuel, timeout) = (limits.fuel, limits.timeout);
        let (done, result) = oneshot::channel();
        spawn("contextra-sandbox-frist", move || {
            let outcome = supervise(store, module, fuel, timeout, slot);
            if done.send(outcome).is_err() {
                // Das Future wurde verworfen; `InterruptOnDrop` hat den Gast schon gestoppt.
            }
        })?;
        result
            .await
            .map_err(|_| SandboxError::Internal("Sandbox-Thread ohne Ergebnis".into()))?
    }
}

fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> Result<(), SandboxError> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .map(drop)
        .map_err(|e| SandboxError::Internal(format!("Thread {name}: {e}")))
}

/// Wartet höchstens `timeout` auf den Gast. Eigene Threads statt Tokio: Dessen Zeitgeber und
/// Blocking-Pool paniken, wenn die Laufzeit des Aufrufers sie nicht hat.
fn supervise(
    store: Store<State>,
    module: Vec<u8>,
    fuel: u64,
    timeout: Duration,
    slot: OwnedSemaphorePermit,
) -> Result<Execution, SandboxError> {
    let engine = store.engine().clone();
    let limit_ms = timeout.as_millis();
    let (sender, receiver) = mpsc::sync_channel(1);
    spawn("contextra-sandbox-gast", move || {
        let outcome = run(store, &module, fuel, limit_ms);
        // Der Platz wird erst frei, wenn der Gast wirklich fertig ist, aber vor dem Ergebnis.
        drop(slot);
        if sender.send(outcome).is_err() {
            // Die Frist ist abgelaufen; der Aufrufer hat bereits `Timeout`.
        }
    })?;
    match receiver.recv_timeout(timeout) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            engine.increment_epoch();
            Err(SandboxError::Timeout { limit_ms })
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(SandboxError::Internal(
            "Gast-Thread ohne Ergebnis beendet".into(),
        )),
    }
}

fn internal(e: wasmtime::Error) -> SandboxError {
    SandboxError::Internal(format!("{e:#}"))
}

fn new_store(limits: &SandboxConfig, input: &[u8]) -> Result<Store<State>, SandboxError> {
    let mut config = Config::new();
    config.consume_fuel(true);
    config.epoch_interruption(true);
    config.max_wasm_stack(MAX_STACK);
    // Ein Speicher je Modul, sonst gälte die Speichergrenze je Speicher.
    config.wasm_multi_memory(false);
    let engine = Engine::new(&config).map_err(internal)?;
    let mut store = Store::new(
        &engine,
        State {
            input: input.to_vec(),
            output: Vec::new(),
            max_output: limits.max_output_bytes,
            max_memory: limits.max_memory_bytes,
        },
    );
    store.limiter(|state| state);
    store.set_fuel(limits.fuel).map_err(internal)?;
    store.set_epoch_deadline(1);
    Ok(store)
}

fn run(
    mut store: Store<State>,
    bytes: &[u8],
    fuel: u64,
    limit_ms: u128,
) -> Result<Execution, SandboxError> {
    let engine = store.engine().clone();
    let module = Module::from_binary(&engine, bytes)
        .map_err(|e| SandboxError::InvalidModule(format!("{e:#}")))?;
    if let Some(import) = module
        .imports()
        .find(|i| i.module() != IMPORT_MODULE || !IMPORTS.contains(&i.name()))
    {
        return Err(SandboxError::ForbiddenImport {
            module: import.module().to_owned(),
            name: import.name().to_owned(),
        });
    }

    let mut linker = Linker::new(&engine);
    link(&mut linker).map_err(internal)?;
    // Auch die `start`-Sektion läuft hier schon unter Fuel und Frist.
    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(|e| classify(e, fuel, limit_ms))?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .map_err(|e| SandboxError::InvalidModule(format!("Export _start: {e:#}")))?;
    start
        .call(&mut store, ())
        .map_err(|e| classify(e, fuel, limit_ms))?;

    let fuel_consumed = fuel.saturating_sub(store.get_fuel().map_err(internal)?);
    Ok(Execution {
        output: std::mem::take(&mut store.data_mut().output),
        fuel_consumed,
    })
}

fn classify(e: wasmtime::Error, fuel: u64, limit_ms: u128) -> SandboxError {
    let e = match e.downcast::<SandboxError>() {
        Ok(own) => return own,
        Err(other) => other,
    };
    match e.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => SandboxError::FuelExhausted { limit: fuel },
        Some(Trap::Interrupt) => SandboxError::Timeout { limit_ms },
        _ => SandboxError::Trap(format!("{e:#}")),
    }
}

fn link(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    linker.func_wrap(IMPORT_MODULE, "input_len", |caller: Caller<'_, State>| {
        // Die Konfiguration begrenzt die Eingabe auf 64 MiB.
        i32::try_from(caller.data().input.len()).map_err(wasmtime::Error::from)
    })?;
    linker.func_wrap(
        IMPORT_MODULE,
        "input_read",
        |mut caller: Caller<'_, State>, ptr: u32| -> wasmtime::Result<()> {
            let len = caller.data().input.len();
            charge(&mut caller, len)?;
            let memory = memory(&mut caller)?;
            let (data, state) = memory.data_and_store_mut(&mut caller);
            let start = usize::try_from(ptr)?;
            let target = start
                .checked_add(state.input.len())
                .and_then(|end| data.get_mut(start..end))
                .ok_or(Trap::MemoryOutOfBounds)?;
            target.copy_from_slice(&state.input);
            Ok(())
        },
    )?;
    linker.func_wrap(
        IMPORT_MODULE,
        "output_write",
        |mut caller: Caller<'_, State>, ptr: u32, len: u32| -> wasmtime::Result<()> {
            let len = usize::try_from(len)?;
            let limit = caller.data().max_output;
            if len > limit.saturating_sub(caller.data().output.len()) {
                return Err(SandboxError::OutputLimit { limit }.into());
            }
            charge(&mut caller, len)?;
            let memory = memory(&mut caller)?;
            let (data, state) = memory.data_and_store_mut(&mut caller);
            let start = usize::try_from(ptr)?;
            let source = start
                .checked_add(len)
                .and_then(|end| data.get(start..end))
                .ok_or(Trap::MemoryOutOfBounds)?;
            state.output.extend_from_slice(source);
            Ok(())
        },
    )?;
    Ok(())
}

/// Host-Kopien kosten Fuel, sonst wäre eine Schleife darüber fast kostenlos.
fn charge(caller: &mut Caller<'_, State>, bytes: usize) -> wasmtime::Result<()> {
    let left = caller.get_fuel()?;
    let rest = left
        .checked_sub(u64::try_from(bytes)?)
        .ok_or(Trap::OutOfFuel)?;
    caller.set_fuel(rest)
}

fn memory(caller: &mut Caller<'_, State>) -> wasmtime::Result<Memory> {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .ok_or_else(|| SandboxError::InvalidModule("Export memory fehlt".into()).into())
}

impl ResourceLimiter for State {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.max_memory {
            return Err(SandboxError::MemoryLimit {
                requested: desired,
                limit: self.max_memory,
            }
            .into());
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > MAX_TABLE_ELEMENTS {
            return Err(SandboxError::TableLimit {
                requested: desired,
                limit: MAX_TABLE_ELEMENTS,
            }
            .into());
        }
        Ok(true)
    }

    fn instances(&self) -> usize {
        1
    }

    fn memories(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        1
    }
}
