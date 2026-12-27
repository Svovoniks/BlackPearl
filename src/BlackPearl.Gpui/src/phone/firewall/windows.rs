// Read the listener's Windows Firewall policy in a background COM apartment.
// No rules, profiles or network settings are changed.
use super::*;
use ::windows::{
    Win32::{
        NetworkManagement::WindowsFirewall::*,
        System::{
            Com::*,
            Environment::ExpandEnvironmentStringsW,
            Ole::IEnumVARIANT,
            Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE},
            SystemInformation::GetSystemDirectoryW,
            Variant::VARIANT,
            Wmi::*,
        },
    },
    core::{BSTR, HSTRING, IUnknown, Interface, PCWSTR, Result, w},
};
use std::{os::windows::ffi::OsStringExt, path::PathBuf};

pub(crate) fn open_settings() -> anyhow::Result<()> {
    let mut folder = [0u16; 260];
    // SAFETY: the buffer length is supplied by the binding.
    let length = unsafe { GetSystemDirectoryW(Some(&mut folder)) } as usize;
    anyhow::ensure!(
        length > 0 && length < folder.len(),
        "Couldn't find the Windows system directory."
    );
    let control =
        PathBuf::from(std::ffi::OsString::from_wide(&folder[..length])).join("control.exe");
    std::process::Command::new(control)
        .args([
            "/name",
            "Microsoft.WindowsFirewall",
            "/page",
            "pageConfigureApps",
        ])
        .spawn()
        .map_err(|_| anyhow::anyhow!("Windows' firewall settings didn't open."))?;
    Ok(())
}

pub(crate) fn read(port: u16, address: Option<&str>) -> Status {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: paired with a successful initialization on this thread.
            unsafe { CoUninitialize() }
        }
    }
    // SAFETY: all COM objects below are local to this synchronous call and
    // released before uninitializing the apartment on this worker.
    if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
        return Status::default();
    }
    let _guard = Apartment;
    let (mut profile, network) = address.and_then(home_network).unwrap_or_default();
    let verdict = policy(port, &mut profile).unwrap_or_default();
    let mut others = vec![];
    let _ = query(
        r"ROOT\SecurityCenter2",
        "SELECT displayName, productState FROM FirewallProduct",
        |row| {
            if let Some(state) = field(row, w!("productState")).and_then(|v| u32::try_from(&v).ok())
                && (state >> 12) & 15 == 1
                && let Some(name) = name(row, w!("displayName"))
                && !others.contains(&name)
            {
                others.push(name);
            }
        },
    );
    Status {
        verdict,
        profile,
        network,
        others,
    }
}

fn policy(port: u16, profile: &mut i32) -> Result<Verdict> {
    let Some(exe) = std::env::current_exe()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
    else {
        return Ok(Verdict::Unknown);
    };
    // SAFETY: the enumerator writes one owned VARIANT per call. QueryInterface
    // verifies the item type before reading the rule and all calls are local.
    unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let current = if *profile == 0 {
            policy.CurrentProfileTypes()?
        } else {
            *profile
        };
        if matches!(current, DOMAIN | PRIVATE | PUBLIC) {
            *profile = current;
        }
        let enumerator: IEnumVARIANT = policy.Rules()?._NewEnum()?.cast()?;
        let mut rules = Rules::default();
        loop {
            let mut item = VARIANT::default();
            let mut count = 0;
            enumerator
                .Next(std::slice::from_mut(&mut item), &mut count)
                .ok()?;
            if count == 0 {
                break;
            }
            let rule: INetFwRule = IDispatch::try_from(&item)
                .and_then(|o| o.cast())
                .or_else(|_| IUnknown::try_from(&item)?.cast())?;
            if rule.Direction()? != NET_FW_RULE_DIR_IN
                || !rule.Enabled()?.as_bool()
                || !matches!(rule.Protocol()?, 6 | 256)
            {
                continue;
            }
            let app = rule.ApplicationName()?.to_string();
            let app = app.trim();
            if !app.is_empty() && !same_program(app, &exe) {
                continue;
            }
            if !port_matches(&rule.LocalPorts()?.to_string(), port, !app.is_empty()) {
                continue;
            }
            if rule.Action()? == NET_FW_ACTION_ALLOW {
                rules.allowed |= rule.Profiles()?;
            } else {
                rules.blocked |= rule.Profiles()?;
            }
        }
        let mut outcomes = Vec::new();
        for kind in [DOMAIN, PRIVATE, PUBLIC] {
            if current & kind == 0 {
                continue;
            }
            let ty = NET_FW_PROFILE_TYPE2(kind);
            outcomes.push(rules.verdict(
                kind,
                policy.get_FirewallEnabled(ty)?.as_bool(),
                policy.get_BlockAllInboundTraffic(ty)?.as_bool(),
                policy.get_DefaultInboundAction(ty)? == NET_FW_ACTION_ALLOW,
                policy.get_NotificationsDisabled(ty)?.as_bool(),
            ));
        }
        Ok(combined(&outcomes))
    }
}

fn same_program(path: &str, exe: &str) -> bool {
    let path = HSTRING::from(path);
    // SAFETY: ExpandEnvironmentStringsW includes the trailing NUL in its size.
    unsafe {
        let size = ExpandEnvironmentStringsW(&path, None);
        if !(1..=32768).contains(&size) {
            return false;
        }
        let mut buf = vec![0; size as usize];
        if ExpandEnvironmentStringsW(&path, Some(&mut buf)) != size {
            return false;
        }
        let path = std::ffi::OsString::from_wide(&buf[..buf.len() - 1]);
        std::path::absolute(path)
            .is_ok_and(|p| p.to_string_lossy().to_lowercase() == exe.to_lowercase())
    }
}

fn home_network(address: &str) -> Option<(i32, Option<String>)> {
    let ip = address.parse::<std::net::IpAddr>().ok()?;
    let index = if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|i| i.ip() == ip)?
        .index?;
    let mut result = None;
    query(
        r"ROOT\StandardCimv2",
        "SELECT InterfaceIndex, Name, NetworkCategory FROM MSFT_NetConnectionProfile",
        |row| {
            if field(row, w!("InterfaceIndex")).and_then(|v| u32::try_from(&v).ok()) != Some(index)
            {
                return;
            }
            let profile =
                match field(row, w!("NetworkCategory")).and_then(|v| u32::try_from(&v).ok()) {
                    Some(0) => PUBLIC,
                    Some(1) => PRIVATE,
                    Some(2) => DOMAIN,
                    _ => return,
                };
            result = Some((profile, name(row, w!("Name"))));
        },
    )
    .ok()?;
    result
}

fn name(row: &IWbemClassObject, key: PCWSTR) -> Option<String> {
    let value = BSTR::try_from(&field(row, key)?).ok()?.to_string();
    (!value.is_empty()).then_some(value)
}

fn field(row: &IWbemClassObject, key: PCWSTR) -> Option<VARIANT> {
    let mut value = VARIANT::default();
    // SAFETY: keys are NUL-terminated constants. VARIANT owns the result.
    unsafe {
        row.Get(key, 0, &mut value, None, None).ok()?;
    }
    Some(value)
}

fn query(space: &str, query: &str, mut visit: impl FnMut(&IWbemClassObject)) -> Result<()> {
    // SAFETY: the local service and cursor live only in this apartment. Use
    // the caller's existing identity and a single-element owned output buffer.
    unsafe {
        let locator: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let empty = BSTR::new();
        let service =
            locator.ConnectServer(&BSTR::from(space), &empty, &empty, &empty, 0, &empty, None)?;
        CoSetProxyBlanket(
            &service,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )?;
        let results = service.ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from(query),
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )?;
        loop {
            let mut rows = [None];
            let mut count = 0;
            results.Next(2000, &mut rows, &mut count).ok()?;
            let Some(item) = rows[0].as_ref() else { break };
            visit(item);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queries_this_windows_process_without_a_listener_or_rule_changes() {
        let exe = std::env::current_exe().unwrap();
        let exe = exe.to_str().unwrap();
        assert!(same_program(exe, exe));
        assert!(!same_program(exe, "other.exe"));
        let start = std::time::Instant::now();
        // A policy-disabled or headless machine may have no active profile.
        let status = read(47830, Some("127.0.0.1"));
        assert!(matches!(status.profile, 0 | DOMAIN | PRIVATE | PUBLIC));
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }
}
