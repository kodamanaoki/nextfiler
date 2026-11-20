//! The system accent can be read again after the apartment that first read it is gone, and reading
//! it leaves no COM state behind on the thread (#3135).
//!
//! `UISettings::new()` goes through the activation factory that `windows-core` caches
//! **process-wide** on the first activation. When that first activation ran inside an apartment
//! that later disappeared, and the process was then left with no apartment at all, COM shut down
//! and freed the cached factory; the next activation on any thread crashed with ACCESS_VIOLATION
//! (0xC0000005) inside `IGenericFactory::ActivateInstance`. `system_accent` now loads the factory
//! without that cache and inside a `ComScope`, so nothing outlives the call.
//!
//! **This needs its own process, which is why it is an integration test.** In the `--lib` binary,
//! whichever test reads the accent first decides the state of the cache and of the process's MTA,
//! and other tests keep apartments alive in parallel. Here nothing else runs, so the first read is
//! the one below and the process really has no apartment between the two threads.
//!
//! Measured on 2026-11-20 with `UISettings::new()`: the process crashed on the second thread 10
//! times out of 10. That failure shows as the whole test binary dying with 0xC0000005, not as an
//! assertion message.
//!
//! The apartment that disappears is a `ComScope` STA ending with its thread. The original sighting
//! was a test thread that showed a visible window: the OS sets up an STA on such a thread and tears
//! it down when the window is destroyed, which is the same shape.

use nextfiler::infrastructure::com_scope::ComScope;
use nextfiler::presentation::theme::color_tokens::system_accent;
use windows::Win32::Foundation::CO_E_NOTINITIALIZED;
use windows::Win32::System::Com::{APTTYPE, APTTYPEQUALIFIER, CoGetApartmentType};

/// The apartment of the calling thread, or the error `CoGetApartmentType` returns.
fn apartment() -> Result<(APTTYPE, APTTYPEQUALIFIER), windows::core::HRESULT> {
    let mut kind = APTTYPE::default();
    let mut qualifier = APTTYPEQUALIFIER::default();
    unsafe { CoGetApartmentType(&mut kind, &mut qualifier) }
        .map(|()| (kind, qualifier))
        .map_err(|e| e.code())
}

#[test]
fn the_accent_survives_the_apartment_that_first_read_it() {
    // The first activation of the process, inside an STA that ends with this thread. When the
    // thread ends, the process has no apartment left.
    let first = std::thread::spawn(|| {
        let _com = ComScope::new();
        system_accent()
    })
    .join()
    .expect("the first read of the accent panicked");

    // A thread without COM, after that apartment is gone. With the process-wide factory cache,
    // this called through the freed factory and the process died here.
    let (second, after) = std::thread::spawn(|| {
        assert_eq!(
            apartment(),
            Err(CO_E_NOTINITIALIZED),
            "the premise is broken: something in this process already set up an apartment"
        );
        let accent = system_accent();
        (accent, apartment())
    })
    .join()
    .expect("the second read of the accent panicked");

    assert_eq!(
        first, second,
        "the accent read after the first apartment was gone differs from the first read"
    );
    // Reading the accent must not leave the thread — or, through `CoIncrementMTAUsage`, the whole
    // process — in an apartment. If it did, every thread that forgot its `ComScope` would run COM
    // calls in the implicit MTA instead of failing with `CO_E_NOTINITIALIZED`.
    assert_eq!(
        after,
        Err(CO_E_NOTINITIALIZED),
        "reading the accent left COM initialized on a thread that had none (an implicit MTA means the process MTA was pinned)"
    );
}
