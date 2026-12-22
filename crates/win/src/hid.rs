//! Safe Rust enumeration of USB HID devices.
//!
//! [`hidapi`]'s `windows-native` backend exposes the Windows HID API through a
//! safe wrapper, so this module contains no `unsafe` code at all. Its job is to
//! turn the platform's per-interface listing into one clean entry per physical
//! device, which is what the UI and config need.
//!
//! A single keyboard typically exposes several HID interfaces (boot keyboard,
//! consumer control, `NKRO`, and QMK Raw HID `0xFF60:0x61`). Grouping by
//! `(vendor_id, product_id)` collapses them into one logical device matching
//! [`key_companion_core::model::HidDeviceId`] and records whether any
//! interface speaks QMK Raw HID.

use hidapi::HidApi;
use key_companion_core::error::{Error, Result};
use key_companion_core::hid_protocol::{RAW_HID_USAGE, RAW_HID_USAGE_PAGE};
use key_companion_core::model::HidDeviceInfo;

/// Keychron's USB vendor id.
const KEYCHRON_VENDOR_ID: u16 = 0x3434;

/// One HID interface as reported by the platform.
///
/// Kept separate from [`hidapi::DeviceInfo`] so interface aggregation can be
/// unit-tested in pure safe Rust without touching real hardware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HidInterface {
    /// USB vendor identifier.
    pub(crate) vendor_id: u16,
    /// USB product identifier.
    pub(crate) product_id: u16,
    /// Manufacturer string, already trimmed.
    pub(crate) manufacturer: String,
    /// Product string, already trimmed.
    pub(crate) product: String,
    /// HID usage page.
    pub(crate) usage_page: u16,
    /// HID usage.
    pub(crate) usage: u16,
}

impl HidInterface {
    /// Whether this interface is QMK Raw HID.
    const fn is_raw_hid(&self) -> bool {
        self.usage_page == RAW_HID_USAGE_PAGE && self.usage == RAW_HID_USAGE
    }
}

/// Enumerates connected USB HID devices.
///
/// Interfaces are grouped into one entry per `(vendor_id, product_id)`,
/// unnamed non-input system devices are filtered out, and the result is sorted so
/// QMK Raw HID devices appear first, then Keychron hardware, then alphabetical
/// product names.
pub fn list_hid_devices() -> Result<Vec<HidDeviceInfo>> {
    let api = HidApi::new().map_err(|error| {
        Error::InputBackend(format!("failed to initialize the HID API: {error}"))
    })?;

    let interfaces = api
        .device_list()
        .map(|device| HidInterface {
            vendor_id: device.vendor_id(),
            product_id: device.product_id(),
            manufacturer: device
                .manufacturer_string()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            product: device
                .product_string()
                .unwrap_or_default()
                .trim()
                .to_owned(),
            usage_page: device.usage_page(),
            usage: device.usage(),
        })
        .collect();

    Ok(aggregate_hid_interfaces(interfaces))
}

/// Groups HID interfaces into one [`HidDeviceInfo`] per logical device.
///
/// Pure and platform-independent: pass the interfaces in any order. Interfaces
/// sharing `(vendor_id, product_id)` are merged, and the result is filtered
/// and sorted for display.
#[must_use]
pub(crate) fn aggregate_hid_interfaces(interfaces: Vec<HidInterface>) -> Vec<HidDeviceInfo> {
    let mut devices: Vec<HidDeviceInfo> = Vec::new();

    for interface in interfaces {
        let existing = devices.iter().position(|device| {
            device.vendor_id == interface.vendor_id && device.product_id == interface.product_id
        });

        if let Some(index) = existing {
            let device = &mut devices[index];
            device.has_raw_hid |= interface.is_raw_hid();
            device.interface_count = device.interface_count.saturating_add(1);
            if device.manufacturer.is_empty() {
                device.manufacturer.clone_from(&interface.manufacturer);
            }
            if device.product.is_empty() {
                device.product.clone_from(&interface.product);
            }
        } else {
            let has_raw_hid = interface.is_raw_hid();
            devices.push(HidDeviceInfo {
                vendor_id: interface.vendor_id,
                product_id: interface.product_id,
                manufacturer: interface.manufacturer,
                product: interface.product,
                has_raw_hid,
                interface_count: 1,
            });
        }
    }

    devices.retain(|device| {
        device.has_raw_hid
            || device.vendor_id == KEYCHRON_VENDOR_ID
            || !(device.manufacturer.is_empty() && device.product.is_empty())
    });

    devices.sort_by(|a, b| {
        b.has_raw_hid
            .cmp(&a.has_raw_hid)
            .then_with(|| is_keychron(b).cmp(&is_keychron(a)))
            .then_with(|| a.product.to_lowercase().cmp(&b.product.to_lowercase()))
            .then_with(|| a.product.cmp(&b.product))
            .then_with(|| a.vendor_id.cmp(&b.vendor_id))
            .then_with(|| a.product_id.cmp(&b.product_id))
    });

    devices
}

/// Whether a device is Keychron hardware.
fn is_keychron(device: &HidDeviceInfo) -> bool {
    device.vendor_id == KEYCHRON_VENDOR_ID
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{HidInterface, aggregate_hid_interfaces};

    fn interface(
        vendor_id: u16,
        product_id: u16,
        manufacturer: &str,
        product: &str,
        usage_page: u16,
        usage: u16,
    ) -> HidInterface {
        HidInterface {
            vendor_id,
            product_id,
            manufacturer: manufacturer.to_owned(),
            product: product.to_owned(),
            usage_page,
            usage,
        }
    }

    #[test]
    fn collapses_a_keyboards_interfaces_into_one_device() {
        // Q11-like device: keyboard, consumer control, and QMK Raw HID.
        let interfaces = vec![
            interface(0x3434, 0x0A11, "Keychron", "Keychron Q11", 0x0001, 0x0006),
            interface(0x3434, 0x0A11, "Keychron", "Keychron Q11", 0x000C, 0x0001),
            interface(0x3434, 0x0A11, "Keychron", "Keychron Q11", 0xFF60, 0x0061),
        ];

        let devices = aggregate_hid_interfaces(interfaces);
        assert_eq!(devices.len(), 1);

        let device = &devices[0];
        assert_eq!(device.vendor_id, 0x3434);
        assert_eq!(device.product_id, 0x0A11);
        assert_eq!(device.manufacturer, "Keychron");
        assert_eq!(device.product, "Keychron Q11");
        assert!(device.has_raw_hid);
        assert_eq!(device.interface_count, 3);
    }

    #[test]
    fn keeps_manufacturer_from_a_later_interface_when_the_first_is_blank() {
        let interfaces = vec![
            interface(0x1234, 0x0001, "", "Widget", 0x0001, 0x0006),
            interface(0x1234, 0x0001, "Acme", "Widget", 0x0001, 0x0006),
        ];

        let devices = aggregate_hid_interfaces(interfaces);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].manufacturer, "Acme");
        assert_eq!(devices[0].interface_count, 2);
    }

    #[test]
    fn merges_same_vid_pid_interfaces_and_backfills_blank_product() {
        let interfaces = vec![
            interface(0x3434, 0x0A11, "", "", 0x0001, 0x0006),
            interface(0x3434, 0x0A11, "Keychron", "Keychron Q11", 0xFF60, 0x0061),
        ];

        let devices = aggregate_hid_interfaces(interfaces);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].manufacturer, "Keychron");
        assert_eq!(devices[0].product, "Keychron Q11");
        assert!(devices[0].has_raw_hid);
        assert_eq!(devices[0].interface_count, 2);
    }

    #[test]
    fn filters_out_unnamed_non_keychron_non_raw_hid_devices() {
        let interfaces = vec![interface(0x1234, 0x5678, "", "", 0x0001, 0x0006)];
        assert_eq!(aggregate_hid_interfaces(interfaces), Vec::new());
    }

    #[test]
    fn keeps_unnamed_keychron_devices() {
        let interfaces = vec![interface(0x3434, 0x0A0A, "", "", 0x0001, 0x0006)];
        let devices = aggregate_hid_interfaces(interfaces);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].product_id, 0x0A0A);
    }

    #[test]
    fn keeps_unnamed_devices_with_raw_hid() {
        let interfaces = vec![interface(0x1234, 0x5678, "", "", 0xFF60, 0x0061)];
        let devices = aggregate_hid_interfaces(interfaces);
        assert_eq!(devices.len(), 1);
        assert!(devices[0].has_raw_hid);
    }

    #[test]
    fn sorts_raw_hid_then_keychron_then_product_name() {
        let interfaces = vec![
            interface(0x1111, 0x0001, "Acme", "Alpha", 0x0001, 0x0006),
            interface(0x3434, 0x0002, "Keychron", "Zeta", 0x0001, 0x0006),
            interface(0x3434, 0x0003, "Keychron", "Beta", 0xFF60, 0x0061),
            interface(0x2222, 0x0004, "Acme", "Gamma", 0xFF60, 0x0061),
        ];

        let devices = aggregate_hid_interfaces(interfaces);
        let names: Vec<&str> = devices
            .iter()
            .map(|device| device.product.as_str())
            .collect();
        assert_eq!(names, ["Beta", "Gamma", "Zeta", "Alpha"]);
    }

    #[test]
    fn sorting_is_alphabetical_within_the_same_priority() {
        let interfaces = vec![
            interface(0x1111, 0x0001, "Acme", "Charlie", 0x0001, 0x0006),
            interface(0x1111, 0x0002, "Acme", "alpha", 0x0001, 0x0006),
            interface(0x1111, 0x0003, "Acme", "Bravo", 0x0001, 0x0006),
        ];

        let devices = aggregate_hid_interfaces(interfaces);
        let names: Vec<&str> = devices
            .iter()
            .map(|device| device.product.as_str())
            .collect();
        assert_eq!(names, ["alpha", "Bravo", "Charlie"]);
    }
}
