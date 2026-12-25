//! Network filters for the account, in the Windows Filtering Platform: below the firewall,
//! so its rules and its on/off switch don't matter, and local connections count too.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    FWP_E_ALREADY_EXISTS, FWP_E_FILTER_NOT_FOUND, FWP_E_IN_USE, FWP_E_PROVIDER_NOT_FOUND,
    FWP_E_SUBLAYER_NOT_FOUND, HANDLE, LocalFree,
};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::System::Rpc::RPC_C_AUTHN_WINNT;
use windows_sys::core::GUID;

use super::sys::{Sid, check, last_error, wide};
use crate::filter_key;

/// Ours, shared by the sandbox accounts of all users of the computer.
const PROVIDER: GUID = GUID::from_u128(0x6a1f3d52_90c4_8b7e_a5d1_3c0e72f94b16);
const SUBLAYER: GUID = GUID::from_u128(0x6a1f3d53_90c4_8b7e_a5d1_3c0e72f94b16);

/// Where the filters are: connecting, accepting a connection, and taking a port at all.
const LAYERS: [(&str, GUID); 6] = [
    ("connect-v4", FWPM_LAYER_ALE_AUTH_CONNECT_V4),
    ("connect-v6", FWPM_LAYER_ALE_AUTH_CONNECT_V6),
    ("accept-v4", FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4),
    ("accept-v6", FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6),
    ("port-v4", FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4),
    ("port-v6", FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6),
];

struct Engine(HANDLE);

impl Engine {
    fn open() -> Result<Self, u32> {
        let mut engine = null_mut();
        // SAFETY: optional pointers are null; `engine` receives the handle.
        check(unsafe { FwpmEngineOpen0(null(), RPC_C_AUTHN_WINNT, null(), null(), &mut engine) })?;
        Ok(Self(engine))
    }

    /// All of `change` or nothing.
    fn change(&self, change: impl FnOnce(HANDLE) -> Result<(), u32>) -> Result<(), u32> {
        // SAFETY: the handle is open while `self` lives.
        unsafe {
            check(FwpmTransactionBegin0(self.0, 0))?;
            let result = change(self.0).and_then(|()| check(FwpmTransactionCommit0(self.0)));
            if result.is_err() {
                FwpmTransactionAbort0(self.0);
            }
            result
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: opened by `open`, closed once.
        unsafe { FwpmEngineClose0(self.0) };
    }
}

/// `code` unless it is one that is fine here.
fn unless(code: u32, fine: &[i32]) -> Result<(), u32> {
    if fine.iter().any(|f| *f as u32 == code) {
        return Ok(());
    }
    check(code)
}

fn key(account: &str, layer: &str) -> GUID {
    GUID::from_u128(filter_key(account, layer))
}

/// Blocks all network use of the account, also after a restart. Replaces earlier filters.
pub fn block(account: &str, sid: &Sid) -> Result<(), u32> {
    // The filter asks whether this descriptor lets the program's user in: only this one.
    let descriptor = Descriptor::new(&format!("O:SYG:SYD:(A;;CC;;;{})", sid.text()?))?;
    let mut blob = FWP_BYTE_BLOB {
        size: descriptor.len,
        data: descriptor.data.cast(),
    };
    let name = wide("Knurl sandbox");
    let description = wide("Blocks the network for commands of AI agents.");
    // The names are only read, though the interface takes pointers it could write through.
    let display = || FWPM_DISPLAY_DATA0 {
        name: name.as_ptr().cast_mut(),
        description: description.as_ptr().cast_mut(),
    };
    let mut provider_key = PROVIDER;
    let engine = Engine::open()?;
    engine.change(|engine| {
        delete_filters(engine, account)?;
        // SAFETY: every pointer is to a local that outlives the calls, which copy what
        // they need. The unions are written by the field that `type` names.
        unsafe {
            let mut provider: FWPM_PROVIDER0 = std::mem::zeroed();
            provider.providerKey = PROVIDER;
            provider.displayData = display();
            provider.flags = FWPM_PROVIDER_FLAG_PERSISTENT;
            unless(
                FwpmProviderAdd0(engine, &provider, null_mut()),
                &[FWP_E_ALREADY_EXISTS],
            )?;
            let mut sublayer: FWPM_SUBLAYER0 = std::mem::zeroed();
            sublayer.subLayerKey = SUBLAYER;
            sublayer.displayData = display();
            sublayer.flags = FWPM_SUBLAYER_FLAG_PERSISTENT;
            sublayer.providerKey = &mut provider_key;
            sublayer.weight = u16::MAX;
            unless(
                FwpmSubLayerAdd0(engine, &sublayer, null_mut()),
                &[FWP_E_ALREADY_EXISTS],
            )?;
            for (layer_name, layer) in LAYERS {
                let mut condition: FWPM_FILTER_CONDITION0 = std::mem::zeroed();
                condition.fieldKey = FWPM_CONDITION_ALE_USER_ID;
                condition.matchType = FWP_MATCH_EQUAL;
                condition.conditionValue.r#type = FWP_SECURITY_DESCRIPTOR_TYPE;
                condition.conditionValue.Anonymous.sd = &mut blob;
                let mut filter: FWPM_FILTER0 = std::mem::zeroed();
                filter.filterKey = key(account, layer_name);
                filter.displayData = display();
                // The second flag: no other filter may allow what this one blocks.
                filter.flags = FWPM_FILTER_FLAG_PERSISTENT | FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT;
                filter.providerKey = &mut provider_key;
                filter.layerKey = layer;
                filter.subLayerKey = SUBLAYER;
                filter.weight.r#type = FWP_EMPTY;
                filter.numFilterConditions = 1;
                filter.filterCondition = &mut condition;
                filter.action.r#type = FWP_ACTION_BLOCK;
                check(FwpmFilterAdd0(engine, &filter, null_mut(), null_mut()))?;
            }
        }
        Ok(())
    })
}

/// Removes the account's filters, and what all accounts share once nobody uses it.
pub fn unblock(account: &str) -> Result<(), u32> {
    let engine = Engine::open()?;
    engine.change(|engine| delete_filters(engine, account))?;
    // SAFETY: the engine is open and the keys are constants.
    unsafe {
        unless(
            FwpmSubLayerDeleteByKey0(engine.0, &SUBLAYER),
            &[FWP_E_IN_USE, FWP_E_SUBLAYER_NOT_FOUND],
        )?;
        unless(
            FwpmProviderDeleteByKey0(engine.0, &PROVIDER),
            &[FWP_E_IN_USE, FWP_E_PROVIDER_NOT_FOUND],
        )
    }
}

fn delete_filters(engine: HANDLE, account: &str) -> Result<(), u32> {
    LAYERS.iter().try_for_each(|(layer, _)| {
        // SAFETY: the engine is open; the key outlives the call.
        let code = unsafe { FwpmFilterDeleteByKey0(engine, &key(account, layer)) };
        unless(code, &[FWP_E_FILTER_NOT_FOUND])
    })
}

/// A security descriptor in one piece of memory.
struct Descriptor {
    data: *mut core::ffi::c_void,
    len: u32,
}

impl Descriptor {
    fn new(text: &str) -> Result<Self, u32> {
        let (text, mut data, mut len) = (wide(text), null_mut(), 0);
        // SAFETY: `text` ends with a zero; the results are written to locals.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut data,
                &mut len,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(Self { data, len })
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion, freed once.
        unsafe { LocalFree(self.data) };
    }
}
