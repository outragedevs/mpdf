//! What the machine says about the session the app runs in and the graphics adapters it has,
//! asked once at the start. On a terminal server without a graphics processor the window is
//! drawn by the CPU painter (`soft`): wgpu would draw on WARP there, a rasterizer that redraws
//! and sends far more than what changed.
//!
//! The decisions are portable so they can be tested anywhere; only [`probe`] asks Windows.
//! Anything the system doesn't answer is `None`, never a guess, and an unknown machine keeps wgpu.

/// One graphics adapter as DXGI lists it.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "only the Windows probe asks the system"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Adapter {
    /// The PCI vendor id.
    pub vendor_id: u32,
    /// Whether DXGI flags it as a software adapter (`DXGI_ADAPTER_FLAG_SOFTWARE`).
    pub software: bool,
}

/// What the machine said about itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Machine {
    /// Whether this process runs in a Remote Desktop session (`SM_REMOTESESSION`).
    pub remote: bool,
    /// Whether the session shown on the machine's own screen (the "glass") is another one than
    /// ours, so ours is shown elsewhere; `None` when either session id is unknown. A session can
    /// be remote without `SM_REMOTESESSION` saying so, as with some remote-graphics setups.
    pub glass_remote: Option<bool>,
    /// Whether any adapter is a real graphics processor ([`has_hardware`]); `None` when the
    /// adapters couldn't be listed.
    pub hardware_adapter: Option<bool>,
}

impl Machine {
    /// Whether the session is shown elsewhere than on the machine's own screen: Remote Desktop
    /// says so, or the glass shows another session. The one definition of a remote session, for
    /// choosing the painter, pacing its frames and noticing the session change while it runs.
    pub(crate) fn shown_remotely(&self) -> bool {
        self.remote || self.glass_remote == Some(true)
    }
}

/// Microsoft's PCI vendor id: the Basic Render Driver, WARP and the Remote Display adapter, none
/// of which is a graphics processor.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "only the Windows probe asks the system"))]
const MICROSOFT: u32 = 0x1414;

/// Whether any of `adapters` is a graphics processor: not flagged as software and not one of
/// Microsoft's.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "only the Windows probe asks the system"))]
pub(crate) fn has_hardware(adapters: &[Adapter]) -> bool {
    adapters.iter().any(|a| !a.software && a.vendor_id != MICROSOFT)
}

/// Whether the glass session is another one than ours, when both are known.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "only the Windows probe asks the system"))]
pub(crate) fn glass_remote(glass_session: Option<u32>, own_session: Option<u32>) -> Option<bool> {
    Some(glass_session? != own_session?)
}

/// Our session id: the one in this process's access token (`token`), which names this session even
/// when the same account is signed in several times; else from the names of the subkeys of
/// `HKCU\Volatile Environment`, which has one, named after the session. None, several or a name
/// that is not a number: unknown.
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "only the Windows probe asks the system"))]
pub(crate) fn own_session_of<S: AsRef<str>>(token: Option<u32>, subkeys: impl FnOnce() -> Option<Vec<S>>) -> Option<u32> {
    token.or_else(|| subkeys().and_then(|names| own_session(&names)))
}

/// Our session id from the subkeys of `HKCU\Volatile Environment` alone ([`own_session_of`]).
#[cfg_attr(not(any(windows, test)), expect(dead_code, reason = "only the Windows probe asks the system"))]
pub(crate) fn own_session<S: AsRef<str>>(subkeys: &[S]) -> Option<u32> {
    match subkeys {
        [only] => only.as_ref().trim().parse().ok(),
        _ => None,
    }
}

/// Ask Windows: `SM_REMOTESESSION`, the glass and own session ids from the registry, and the
/// adapters DXGI lists. Any failure gives `None` for that field (logged at debug level).
#[cfg(windows)]
pub(crate) fn probe() -> Machine {
    Machine { hardware_adapter: adapters().map(|list| has_hardware(&list)), ..session() }
}

/// Ask Windows about the session alone, as it is now (no adapters: `hardware_adapter` is `None`).
/// Cheap enough to ask again whenever the window's size or scale changes.
#[cfg(windows)]
pub(crate) fn session() -> Machine {
    Machine {
        remote: winsafe::GetSystemMetrics(winsafe::co::SM::REMOTESESSION) != 0,
        glass_remote: glass_remote(glass_session(), own_session_id()),
        hardware_adapter: None,
    }
}

/// `GlassSessionId` under `HKLM\SYSTEM\CurrentControlSet\Control\Terminal Server`.
#[cfg(windows)]
fn glass_session() -> Option<u32> {
    let value = winsafe::HKEY::LOCAL_MACHINE.RegGetValue(
        Some(r"SYSTEM\CurrentControlSet\Control\Terminal Server"),
        Some("GlassSessionId"),
        winsafe::co::RRF::RT_REG_DWORD,
    );
    match value {
        Ok(winsafe::RegistryValue::Dword(id)) => Some(id),
        Ok(_) => None,
        Err(e) => {
            log::debug!("glass session: {e}");
            None
        }
    }
}

/// This session's id: the process token's, else the one subkey of `HKCU\Volatile Environment`.
#[cfg(windows)]
fn own_session_id() -> Option<u32> {
    own_session_of(crate::single_instance::session_id(), volatile_environment_subkeys)
}

/// The names of the subkeys of `HKCU\Volatile Environment`.
#[cfg(windows)]
fn volatile_environment_subkeys() -> Option<Vec<String>> {
    // A user has a handful of sessions at most; the cap only bounds a runaway enumeration.
    const MAX_SUBKEYS: usize = 64;
    let key = winsafe::HKEY::CURRENT_USER
        .RegOpenKeyEx(Some("Volatile Environment"), winsafe::co::REG_OPTION::default(), winsafe::co::KEY::READ)
        .map_err(|e| log::debug!("own session: {e}"))
        .ok()?;
    let names = key
        .RegEnumKeyEx()
        .and_then(|names| names.take(MAX_SUBKEYS + 1).collect::<winsafe::SysResult<Vec<String>>>())
        .map_err(|e| log::debug!("own session: {e}"))
        .ok()?;
    Some(names)
}

/// The adapters DXGI lists (`CreateDXGIFactory1`, `EnumAdapters1`, `GetDesc1`).
#[cfg(windows)]
fn adapters() -> Option<Vec<Adapter>> {
    use winsafe::prelude::*;
    // A machine has a handful of adapters; the cap only bounds a runaway enumeration.
    const MAX_ADAPTERS: usize = 64;
    let factory = winsafe::CreateDXGIFactory1().map_err(|e| log::debug!("graphics adapters: {e}")).ok()?;
    let mut list = Vec::new();
    for adapter in factory.EnumAdapters1().take(MAX_ADAPTERS) {
        // One adapter that can't be read makes the whole list unknown, not shorter: a list
        // without it could look like Microsoft's adapters alone and pick the CPU painter on a
        // machine with a graphics processor. Unknown keeps wgpu, which is safe either way.
        let desc = adapter.and_then(|a| a.GetDesc1()).map_err(|e| log::debug!("graphics adapters: {e}")).ok()?;
        list.push(Adapter { vendor_id: desc.VendorId, software: desc.flags.has(winsafe::co::DXGI_ADAPTER_FLAG::SOFTWARE) });
    }
    Some(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microsoft_and_software_adapters_are_not_hardware() {
        assert!(!has_hardware(&[Adapter { vendor_id: 0x1414, software: true }, Adapter { vendor_id: 0x1414, software: false }]));
        assert!(has_hardware(&[Adapter { vendor_id: 0x10DE, software: false }]));
        assert!(!has_hardware(&[Adapter { vendor_id: 0x10DE, software: true }]), "flagged software");
        assert!(has_hardware(&[Adapter { vendor_id: 0x1414, software: true }, Adapter { vendor_id: 0x1002, software: false }]));
        assert!(!has_hardware(&[]));
    }

    #[test]
    fn the_glass_session_is_remote_when_it_is_not_ours() {
        assert_eq!(glass_remote(Some(1), Some(2)), Some(true));
        assert_eq!(glass_remote(Some(2), Some(2)), Some(false));
        assert_eq!(glass_remote(None, Some(2)), None);
        assert_eq!(glass_remote(Some(1), None), None);
    }

    #[test]
    fn a_session_is_remote_when_remote_desktop_or_the_glass_says_so() {
        let m = |remote, glass_remote| Machine { remote, glass_remote, hardware_adapter: None };
        assert!(m(true, None).shown_remotely());
        assert!(m(true, Some(false)).shown_remotely(), "Remote Desktop says so");
        assert!(m(false, Some(true)).shown_remotely(), "another session is on the glass");
        assert!(!m(false, Some(false)).shown_remotely());
        assert!(!m(false, None).shown_remotely(), "unknown is not remote");
    }

    /// The process token names our session even when the account is signed in several times
    /// (several subkeys); the registry is asked only without it.
    #[test]
    fn our_session_comes_from_the_token_first() {
        let several = || Some(vec!["1", "3"]);
        assert_eq!(own_session_of(Some(3), several), Some(3));
        assert_eq!(own_session_of(None, several), None, "several sign-ins, no token: unknown");
        assert_eq!(own_session_of(None, || Some(vec!["2"])), Some(2));
        assert_eq!(own_session_of(Some(4), || -> Option<Vec<&str>> { panic!("not asked") }), Some(4));
    }

    #[test]
    fn our_session_is_the_one_volatile_environment_subkey() {
        assert_eq!(own_session(&["2"]), Some(2));
        assert_eq!(own_session::<&str>(&[]), None);
        assert_eq!(own_session(&["1", "2"]), None, "more than one: unknown");
        assert_eq!(own_session(&["Console"]), None);
        assert_eq!(own_session(&["-1"]), None);
    }

    /// Asks the machine it runs on; prints the answer, so a run on a test machine shows it.
    #[cfg(windows)]
    #[test]
    fn the_probe_answers_without_failing() {
        let machine = probe();
        println!("probe: {machine:?}");
        assert!(machine.hardware_adapter.is_some(), "DXGI lists the adapters on every supported Windows");
    }
}
