//! Is the DJI controller (RC 2) plugged in? The menu-bar app polls this
//! cheaply to pull flight logs by itself. It reads the USB device tree with
//! `ioreg` (no USB access, so it never disturbs a transfer in progress) and
//! looks for the same device `mtp-detect` reports: DJI's USB vendor id
//! (`2ca3`) with an `RC` product name. The drone itself is not matched: it
//! mounts as a drive and has its own flow.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))] // used by the menu-bar app

use std::process::Command;

/// DJI's USB vendor id.
pub const DJI_VENDOR: u32 = 0x2ca3;

/// One USB device from `ioreg -p IOUSB -l -w0`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct UsbDevice {
    pub vendor: Option<u32>,
    pub product: Option<u32>,
    pub name: String,
}

/// The devices in `ioreg` output: one block per `+-o` line, with its
/// `"idVendor" = N`, `"idProduct" = N` and `"USB Product Name" = "..."` lines.
pub fn parse_ioreg(out: &str) -> Vec<UsbDevice> {
    let mut v: Vec<UsbDevice> = Vec::new();
    for line in out.lines() {
        if line.contains("+-o ") {
            v.push(UsbDevice::default());
            continue;
        }
        let Some(d) = v.last_mut() else { continue };
        let l = line.trim_start_matches(|c: char| c == '|' || c.is_whitespace());
        let num = |key: &str| {
            l.strip_prefix(key)
                .and_then(|r| r.trim().strip_prefix('='))
                .and_then(|r| r.trim().parse::<u32>().ok())
        };
        if let Some(n) = num("\"idVendor\"") {
            d.vendor = Some(n);
        } else if let Some(n) = num("\"idProduct\"") {
            d.product = Some(n);
        } else if let Some(r) = l
            .strip_prefix("\"USB Product Name\"")
            .and_then(|r| r.trim().strip_prefix('='))
        {
            d.name = r.trim().trim_matches('"').to_string();
        }
    }
    v
}

/// A DJI controller: DJI vendor id and a product name starting with `RC`
/// (RC 2, RC Pro, RC N3 ...).
pub fn has_controller(devices: &[UsbDevice]) -> bool {
    devices
        .iter()
        .any(|d| d.vendor == Some(DJI_VENDOR) && d.name.trim().to_uppercase().starts_with("RC"))
}

/// Ask `ioreg` (macOS). Any failure counts as "not plugged in".
pub fn controller_present() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    let Ok(o) = Command::new("ioreg")
        .args(["-p", "IOUSB", "-l", "-w0"])
        .output()
    else {
        return false;
    };
    has_controller(&parse_ioreg(&String::from_utf8_lossy(&o.stdout)))
}

/// Debounce for auto-pull: at most one pull per plug-in. A plug-in ends only
/// after the controller has been missing for `GONE_POLLS` polls in a row, so
/// a brief USB re-enumeration (the MTP session itself can cause one) does not
/// count as unplugging.
#[derive(Debug, Default)]
pub struct Plug {
    present: bool,
    missing: u32,
    /// A plug-in that has not been pulled yet.
    pending: bool,
}

pub const GONE_POLLS: u32 = 3;

impl Plug {
    /// Feed one poll. Returns true when a pull should start now: the
    /// controller is plugged in, this plug-in has not been pulled, and the
    /// app is idle. If busy, the pull waits (still pending) until idle.
    pub fn poll(&mut self, present: bool, idle: bool, enabled: bool) -> bool {
        if present {
            self.missing = 0;
            if !self.present {
                self.present = true;
                self.pending = true;
            }
        } else if self.present {
            self.missing += 1;
            if self.missing >= GONE_POLLS {
                self.present = false;
                self.pending = false;
            }
        }
        if self.pending && enabled && idle && present {
            self.pending = false;
            return true;
        }
        // turned off while plugged in: this plug-in is not pulled later either
        if !enabled {
            self.pending = false;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IOREG: &str = "+-o Root  <class IORegistryEntry>\n\
  +-o AppleUSBXHCI  <class AppleUSBXHCI>\n\
    | +-o USB Keyboard@01100000  <class IOUSBHostDevice>\n\
    | |   {\n\
    | |     \"idVendor\" = 1452\n\
    | |     \"idProduct\" = 700\n\
    | |     \"USB Product Name\" = \"USB Keyboard\"\n\
    | |   }\n\
    | +-o RC 2@01200000  <class IOUSBHostDevice>\n\
    | |   {\n\
    | |     \"idProduct\" = 32\n\
    | |     \"USB Product Name\" = \"RC 2\"\n\
    | |     \"idVendor\" = 11427\n\
    | |   }\n";

    #[test]
    fn finds_the_controller() {
        let d = parse_ioreg(IOREG);
        assert_eq!(d.len(), 4);
        assert_eq!(
            d[3],
            UsbDevice {
                vendor: Some(0x2ca3),
                product: Some(0x20),
                name: "RC 2".into()
            }
        );
        assert!(has_controller(&d));
    }

    #[test]
    fn keyboard_and_a_dji_drone_are_not_the_controller() {
        let drone = IOREG.replace("RC 2", "Fake Copter");
        assert!(!has_controller(&parse_ioreg(&drone)));
        assert!(!has_controller(&parse_ioreg("")));
        let other_vendor = IOREG.replace("11427", "1234");
        assert!(!has_controller(&parse_ioreg(&other_vendor)));
    }

    #[test]
    fn pulls_once_per_plug_in() {
        let mut p = Plug::default();
        assert!(!p.poll(false, true, true));
        assert!(p.poll(true, true, true)); // plugged in: pull
        for _ in 0..10 {
            assert!(!p.poll(true, true, true)); // still plugged in: no repeat
        }
        // a short blip does not end the plug-in
        assert!(!p.poll(false, true, true));
        assert!(!p.poll(true, true, true));
        // a real unplug does, and the next plug-in pulls again
        for _ in 0..GONE_POLLS {
            assert!(!p.poll(false, true, true));
        }
        assert!(p.poll(true, true, true));
    }

    #[test]
    fn waits_while_busy_and_respects_the_setting() {
        let mut p = Plug::default();
        assert!(!p.poll(true, false, true)); // busy: wait
        assert!(!p.poll(true, false, true));
        assert!(p.poll(true, true, true)); // idle now
        // off: never pulls, and does not pull later for the same plug-in
        let mut q = Plug::default();
        assert!(!q.poll(true, true, false));
        assert!(!q.poll(true, true, true));
    }
}
