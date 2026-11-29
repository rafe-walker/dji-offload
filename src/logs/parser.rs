//! The real decoder, a thin adapter over `dji-log-parser` (pinned exactly in
//! Cargo.toml). Everything else talks to the `LogParser` trait, so none of the
//! logic needs a real log, key or network to be tested.

use anyhow::{Context, Result};
use dji_log_parser::DJILog;
use dji_log_parser::keychain::KeychainFeaturePoint;
use dji_log_parser::record::osd::{FlightAction, GoHomeStatus};

use super::decode::{Decoded, LogMeta, LogParser, OpenLog, Sample};

pub struct DjiParser;

struct Opened(DJILog);

impl LogParser for DjiParser {
    fn open(&self, bytes: Vec<u8>) -> Result<Box<dyn OpenLog>> {
        let log = DJILog::from_bytes(bytes)
            .map_err(|e| anyhow::anyhow!("not a readable DJI flight record: {e}"))?;
        Ok(Box::new(Opened(log)))
    }
}

type Keychains = Vec<Vec<KeychainFeaturePoint>>;

impl OpenLog for Opened {
    fn meta(&self) -> LogMeta {
        let d = &self.0.details;
        LogMeta {
            log_version: self.0.version,
            product: format!("{:?}", d.product_type),
            start_utc: (d.start_time.timestamp() != 0).then_some(d.start_time),
            total_time_s: d.total_time,
            aircraft_serial: d.aircraft_sn.clone(),
            battery_serial: d.battery_sn.clone(),
            app_version: d.app_version.clone(),
        }
    }

    fn fetch_keychains(&self, api_key: &str) -> Result<String> {
        // The parser's errors never include the key.
        let k = self
            .0
            .fetch_keychains(api_key)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        serde_json::to_string(&k).context("serialising keychains")
    }

    fn decode(&self, keychains: Option<&str>) -> Result<Decoded> {
        let k: Option<Keychains> = match keychains {
            Some(j) => {
                Some(serde_json::from_str(j).context("cached keychains are not valid JSON")?)
            }
            None => None,
        };
        let frames = self.0.frames_iter(k).map_err(|e| anyhow::anyhow!("{e}"))?;
        let mut out = Decoded::default();
        for f in frames {
            if out.aircraft_serial.is_none() {
                out.aircraft_serial = f.serial.aircraft.clone();
            }
            if out.battery_serial.is_none() {
                out.battery_serial = f.serial.battery1.clone();
            }
            if let Some(v) = f.firmware.aircraft.clone().filter(|v| !v.is_empty()) {
                out.aircraft_firmware = Some(v);
            }
            if let Some(v) = f
                .firmware
                .remote_controller
                .clone()
                .filter(|v| !v.is_empty())
            {
                out.rc_firmware = Some(v);
            }
            let rth = matches!(f.osd.go_home_status, Some(s) if !matches!(s, GoHomeStatus::Standby))
                || matches!(
                    f.osd.flight_action,
                    Some(
                        FlightAction::WarningPowerGoHome
                            | FlightAction::SmartPowerGoHome
                            | FlightAction::LowVoltageGoHome
                            | FlightAction::RCOnekeyGoHome
                            | FlightAction::AppAutoGoHome
                            | FlightAction::OutOfControlGoHome
                            | FlightAction::ApiAutoGoHome
                    )
                );
            let home = (f.home.latitude != 0.0 || f.home.longitude != 0.0)
                .then_some((f.home.latitude, f.home.longitude));
            out.samples.push(Sample {
                t: f.osd.fly_time,
                lat: f.osd.latitude,
                lon: f.osd.longitude,
                height_m: f.osd.height,
                h_speed_ms: f.osd.h_speed,
                battery_pct: Some(f.battery.charge_level),
                is_photo: f.camera.is_photo,
                is_video: f.camera.is_video,
                warn: !f.app.warn.is_empty(),
                rth,
                home,
                gimbal_pitch: f.gimbal.pitch,
                gimbal_yaw: f.gimbal.yaw,
                heading: f.osd.yaw,
            });
        }
        Ok(out)
    }
}
