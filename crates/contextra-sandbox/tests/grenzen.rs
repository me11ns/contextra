//! Jede Grenze einzeln; der Gast steht als WAT daneben.

use std::time::Duration;

use contextra_sandbox::{Execution, Sandbox, SandboxConfig, SandboxError, MAX_TABLE_ELEMENTS};

fn wasm(wat: &str) -> Result<Vec<u8>, wat::Error> {
    wat::parse_str(wat)
}

/// Modul mit den drei erlaubten Importen, `pages` Speicherseiten und `body` als `_start`.
fn guest(pages: u32, body: &str) -> Result<Vec<u8>, wat::Error> {
    wasm(&format!(
        r#"(module
          (import "contextra" "input_len" (func $len (result i32)))
          (import "contextra" "input_read" (func $read (param i32)))
          (import "contextra" "output_write" (func $write (param i32 i32)))
          (memory (export "memory") {pages})
          (func (export "_start") {body}))"#
    ))
}

const ENDLESS: &str = "(loop $l br $l)";

async fn run(
    config: SandboxConfig,
    module: &[u8],
    input: &[u8],
) -> Result<Execution, SandboxError> {
    Sandbox::new(config)?.execute(module, input).await
}

fn default() -> SandboxConfig {
    SandboxConfig::default()
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn echo_returns_input_and_counts_fuel() -> TestResult {
    let echo = guest(
        1,
        "i32.const 0 call $read i32.const 0 call $len call $write",
    )?;
    let done = run(default(), &echo, b"hallo").await?;
    assert_eq!(done.output, b"hallo");
    assert!(done.fuel_consumed >= 10, "beide Kopien kosten Fuel");
    Ok(())
}

#[tokio::test]
async fn endless_loop_exhausts_fuel() -> TestResult {
    let module = guest(1, ENDLESS)?;
    let config = SandboxConfig {
        fuel: 10_000,
        ..default()
    };
    let result = run(config, &module, b"").await;
    assert!(
        matches!(result, Err(SandboxError::FuelExhausted { limit: 10_000 })),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn start_section_is_under_fuel_too() -> TestResult {
    let module = wasm(r#"(module (func $s (loop $l br $l)) (start $s) (func (export "_start")))"#)?;
    let config = SandboxConfig {
        fuel: 10_000,
        ..default()
    };
    let result = run(config, &module, b"").await;
    assert!(
        matches!(result, Err(SandboxError::FuelExhausted { .. })),
        "{result:?}"
    );
    Ok(())
}

/// Läuft auf der Ein-Thread-Laufzeit: Blockierte der Gast den Executor, feuerte der Zeitgeber nicht.
/// Danach muss der Platz frei werden, sonst rechnet der Gast nach der Rückkehr weiter.
#[tokio::test]
async fn timeout_returns_and_stops_the_guest() -> TestResult {
    let module = guest(1, ENDLESS)?;
    let sandbox = Sandbox::new(SandboxConfig {
        fuel: 4_000_000_000,
        timeout: Duration::from_millis(100),
        max_concurrent: 1,
        ..default()
    })?;
    let started = tokio::time::Instant::now();
    let result = sandbox.execute(&module, b"").await;
    assert!(
        matches!(result, Err(SandboxError::Timeout { limit_ms: 100 })),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_slot_frees(&sandbox).await
}

#[tokio::test]
async fn dropped_future_stops_the_guest() -> TestResult {
    let module = guest(1, ENDLESS)?;
    let sandbox = Sandbox::new(SandboxConfig {
        fuel: 4_000_000_000,
        timeout: Duration::from_secs(60),
        max_concurrent: 1,
        ..default()
    })?;
    let cancelled =
        tokio::time::timeout(Duration::from_millis(100), sandbox.execute(&module, b"")).await;
    assert!(cancelled.is_err());
    assert_slot_frees(&sandbox).await
}

async fn assert_slot_frees(sandbox: &Sandbox) -> TestResult {
    let empty = guest(1, "")?;
    for _ in 0..100 {
        match sandbox.execute(&empty, b"").await {
            // Auch ein Zeitablauf der Probe heißt: Sie hat den Platz bekommen.
            Ok(_) | Err(SandboxError::Timeout { .. }) => return Ok(()),
            Err(SandboxError::Busy { .. }) => tokio::time::sleep(Duration::from_millis(10)).await,
            Err(other) => return Err(other.into()),
        }
    }
    Err("der abgebrochene Gast belegt seinen Platz noch".into())
}

#[tokio::test]
async fn second_concurrent_call_is_rejected() -> TestResult {
    let module = guest(1, ENDLESS)?;
    let sandbox = Sandbox::new(SandboxConfig {
        fuel: 4_000_000_000,
        timeout: Duration::from_millis(200),
        max_concurrent: 1,
        ..default()
    })?;
    let (first, second) =
        tokio::join!(sandbox.execute(&module, b""), sandbox.execute(&module, b""));
    assert!(
        matches!(first, Err(SandboxError::Timeout { .. })),
        "{first:?}"
    );
    assert!(
        matches!(second, Err(SandboxError::Busy { limit: 1 })),
        "{second:?}"
    );
    Ok(())
}

#[tokio::test]
async fn memory_limit_applies_to_initial_size_and_growth() -> TestResult {
    let config = SandboxConfig {
        max_memory_bytes: 2 * 65_536,
        ..default()
    };
    for module in [guest(3, "")?, guest(1, "i32.const 2 memory.grow drop")?] {
        let result = run(config.clone(), &module, b"").await;
        assert!(
            matches!(
                result,
                Err(SandboxError::MemoryLimit {
                    requested: 196_608,
                    limit: 131_072
                })
            ),
            "{result:?}"
        );
    }
    run(config, &guest(1, "i32.const 1 memory.grow drop")?, b"").await?;
    Ok(())
}

#[tokio::test]
async fn second_memory_is_rejected() -> TestResult {
    let module = wasm(r#"(module (memory 1) (memory 1) (func (export "_start")))"#)?;
    let result = run(default(), &module, b"").await;
    assert!(
        matches!(result, Err(SandboxError::InvalidModule(_))),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn table_limit_applies() -> TestResult {
    let size = MAX_TABLE_ELEMENTS + 1;
    let module = wasm(&format!(
        r#"(module (table {size} funcref) (func (export "_start")))"#
    ))?;
    let result = run(default(), &module, b"").await;
    assert!(
        matches!(result, Err(SandboxError::TableLimit { .. })),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn output_limit_applies_to_the_sum() -> TestResult {
    let config = SandboxConfig {
        max_output_bytes: 8,
        ..default()
    };
    let exact = guest(1, "i32.const 0 i32.const 8 call $write")?;
    assert_eq!(run(config.clone(), &exact, b"").await?.output.len(), 8);
    let over = guest(
        1,
        "i32.const 0 i32.const 8 call $write i32.const 0 i32.const 1 call $write",
    )?;
    let result = run(config, &over, b"").await;
    assert!(
        matches!(result, Err(SandboxError::OutputLimit { limit: 8 })),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn input_limit_applies() -> TestResult {
    let config = SandboxConfig {
        max_input_bytes: 4,
        ..default()
    };
    let result = run(config, &guest(1, "")?, b"12345").await;
    assert!(
        matches!(
            result,
            Err(SandboxError::InputTooLarge { len: 5, limit: 4 })
        ),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn module_limit_applies() -> TestResult {
    let module = guest(1, "")?;
    let config = SandboxConfig {
        max_module_bytes: module.len() - 1,
        ..default()
    };
    let result = run(config, &module, b"").await;
    assert!(
        matches!(result, Err(SandboxError::ModuleTooLarge { .. })),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn file_and_network_imports_are_forbidden() -> TestResult {
    for (module_name, name) in [
        ("wasi_snapshot_preview1", "path_open"),
        ("wasi_snapshot_preview1", "sock_send"),
        ("contextra", "host_cloud_query"),
        ("env", "input_len"),
    ] {
        let module = wasm(&format!(
            r#"(module (import "{module_name}" "{name}" (func)) (func (export "_start")))"#
        ))?;
        let result = run(default(), &module, b"").await;
        assert!(
            matches!(&result, Err(SandboxError::ForbiddenImport { name: n, .. }) if n == name),
            "{module_name}.{name}: {result:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn missing_start_is_not_success() -> TestResult {
    let result = run(default(), &wasm("(module)")?, b"").await;
    assert!(
        matches!(result, Err(SandboxError::InvalidModule(_))),
        "{result:?}"
    );
    Ok(())
}

#[tokio::test]
async fn trap_and_out_of_bounds_are_errors() -> TestResult {
    for body in [
        "unreachable",
        // Endlose Rekursion: `_start` ist Funktion 3 nach den drei Importen.
        "call 3",
        "i32.const 65535 i32.const 2 call $write",
        "i32.const -1 call $read",
    ] {
        let result = run(default(), &guest(1, body)?, b"x").await;
        assert!(
            matches!(result, Err(SandboxError::Trap(_))),
            "{body}: {result:?}"
        );
    }
    Ok(())
}

#[test]
fn invalid_config_is_rejected_not_clamped() {
    let cases: [(&str, SandboxConfig); 10] = [
        (
            "fuel",
            SandboxConfig {
                fuel: 0,
                ..default()
            },
        ),
        (
            "fuel",
            SandboxConfig {
                fuel: u64::MAX,
                ..default()
            },
        ),
        (
            "timeout",
            SandboxConfig {
                timeout: Duration::ZERO,
                ..default()
            },
        ),
        (
            "timeout",
            SandboxConfig {
                timeout: Duration::from_secs(601),
                ..default()
            },
        ),
        (
            "max_memory_bytes",
            SandboxConfig {
                max_memory_bytes: 65_537,
                ..default()
            },
        ),
        (
            "max_input_bytes",
            SandboxConfig {
                max_input_bytes: usize::MAX,
                ..default()
            },
        ),
        (
            "max_output_bytes",
            SandboxConfig {
                max_output_bytes: usize::MAX,
                ..default()
            },
        ),
        (
            "max_module_bytes",
            SandboxConfig {
                max_module_bytes: 0,
                ..default()
            },
        ),
        (
            "max_concurrent",
            SandboxConfig {
                max_concurrent: 0,
                ..default()
            },
        ),
        (
            "max_concurrent",
            SandboxConfig {
                max_concurrent: 257,
                ..default()
            },
        ),
    ];
    for (expected, config) in cases {
        let result = Sandbox::new(config);
        assert!(
            matches!(&result, Err(SandboxError::InvalidConfig { field, .. }) if *field == expected),
            "{expected}: {result:?}"
        );
    }
    assert!(Sandbox::new(default()).is_ok());
}

/// Minimaler Executor ohne Tokio-Laufzeit.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: std::sync::Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = std::sync::Arc::new(Unpark(std::thread::current())).into();
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        std::thread::park();
    }
}

/// Zeitgrenze und Ergebnis dürfen an keiner Tokio-Ausstattung hängen (Zero-Panic).
async fn works_and_times_out() -> TestResult {
    run(default(), &guest(1, "")?, b"").await?;
    let config = SandboxConfig {
        fuel: 4_000_000_000,
        timeout: Duration::from_millis(100),
        ..default()
    };
    let result = run(config, &guest(1, ENDLESS)?, b"").await;
    assert!(
        matches!(result, Err(SandboxError::Timeout { limit_ms: 100 })),
        "{result:?}"
    );
    Ok(())
}

#[test]
fn runs_without_tokio_timer() -> TestResult {
    tokio::runtime::Builder::new_current_thread()
        .build()?
        .block_on(works_and_times_out())
}

#[test]
fn runs_without_tokio_runtime() -> TestResult {
    block_on(works_and_times_out())
}
