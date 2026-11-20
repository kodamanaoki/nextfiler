//! The system accent can be read again after the apartment that first read it is gone (#3135).
//!
//! `windows-core` caches the activation factory of a WinRT class **process-wide** on its first
//! activation. When that first activation runs inside an apartment that later disappears, and the
//! process is then left with no apartment at all, COM shuts down and the cached factory is freed;
//! the next `UISettings::new` on any thread crashes with ACCESS_VIOLATION (0xC0000005) inside
//! `IGenericFactory::ActivateInstance`. `system_accent` pins the process's MTA before activating
//! (`com_scope::keep_process_mta`), so COM never shuts down.
//!
//! **This needs its own process, which is why it is an integration test.** The cache is primed
//! once per process, and in the `--lib` binary whichever test reads the accent first primes it —
//! often on a thread with no COM, where `windows-core` pins an MTA by itself and the crash cannot
//! happen. Here nothing else runs, so the first activation is the one below and nothing but the
//! pin keeps COM alive across the two threads.
//!
//! Measured on 2026-11-20 without the pin: the process crashed on the second thread 10 times out
//! of 10. A failure therefore shows as the whole test binary dying with 0xC0000005, not as an
//! assertion message.
//!
//! The apartment that disappears is a `ComScope` STA ending with its thread. The original sighting
//! was a test thread that showed a visible window: the OS sets up an STA on such a thread and tears
//! it down when the window is destroyed, which is the same shape.

use nextfiler::infrastructure::com_scope::ComScope;
use nextfiler::presentation::theme::color_tokens::system_accent;

#[test]
fn the_accent_survives_the_apartment_that_first_read_it() {
    // The first activation of the process, inside an STA that ends with this thread. When the
    // thread ends, the process has no apartment left unless the MTA was pinned.
    let first = std::thread::spawn(|| {
        let _com = ComScope::new();
        system_accent()
    })
    .join()
    .expect("the first read of the accent panicked");

    // A thread without COM, after that apartment is gone. Without the pin, this calls through the
    // freed factory and the process dies here.
    let second = std::thread::spawn(system_accent)
        .join()
        .expect("the second read of the accent panicked");

    assert_eq!(
        first, second,
        "the accent read after the first apartment was gone differs from the first read"
    );
}
