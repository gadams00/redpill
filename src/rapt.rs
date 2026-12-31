//! Decoder for RAPT Pill BLE advertisements.
//!
//! The Pill broadcasts manufacturer-specific data with company id 0x4152 ("RA", little-endian
//! on the wire). The payload that follows the company id is 23 bytes, big-endian:
//!
//! ```text
//! "PT"                       (together with the company id this spells "RAPT")
//! v1: version=1, mac[6], temp u16, gravity f32, x i16, y i16, z i16, battery i16
//! v2: version=2, reserved u8, gravity_velocity_valid u8, gravity_velocity f32,
//!     temp u16, gravity f32, x i16, y i16, z i16, battery i16
//! ```
//!
//! Layout taken from the Home Assistant `rapt-ble` parser. Verified against a real v2 Pill:
//! temperature, gravity and battery matched the RAPT app (24.6 C / SG 1.275 vs. 24.3-24.6 C / 1.2765).
//! Firmware 2.0 adds a 24-byte packet, undocumented by RAPT (layout from rapt-ble issue #35):
//!
//! ```text
//! "PT", 0xB7, mac[6], 0x01, gravity u16 (x10000), tilt u16 (x100), temp i16 (x100),
//! battery u16 (x100), velocity i16, firmware[3], flags u8
//! ```
//!
//! Missing values are 0xFFFF (0x8000 for temperature). On one Pill on 2.0.1 this was the only packet
//! seen carrying readings (checked against RAPT Brew: 0.998 SG, 21.4 C), so it is decoded too.
//! On 2.0.2 the same Pill sends the 23-byte v2 packet again, alongside filled 24-byte ones.

pub const COMPANY_ID: u16 = 0x4152;
const PAYLOAD_LEN: usize = 23;
const FW2_LEN: usize = 24;
/// Gravity outside this range is treated as junk. The Pill sends wild values (e.g. 86.4 or 55.2)
/// in its first packets after waking up, before the reading settles.
const SG_PLAUSIBLE: core::ops::RangeInclusive<f32> = 0.9..=1.3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub temp_c: f32,
    /// Specific gravity, e.g. 1.050.
    pub gravity: f32,
    /// Battery charge in percent (the Pill does not report volts).
    pub battery_pct: u8,
}

/// Why a packet with the RAPT company id gave no usable reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rejected {
    /// A normal metrics packet whose gravity is implausible. The decoded values are kept so the
    /// user can see them.
    Gravity(Reading),
    /// A 24-byte packet without values, or the `PTdPill..` identification packet.
    Status,
    /// Anything else, e.g. a format newer than this decoder.
    Unknown,
}

/// Parse the manufacturer-data payload (the bytes after the 2-byte company id).
pub fn parse(payload: &[u8]) -> Result<Reading, Rejected> {
    if payload.starts_with(b"PTdPill") {
        return Err(Rejected::Status);
    }
    if payload.len() == FW2_LEN && payload.starts_with(b"PT\xb7") {
        return parse_fw2(payload);
    }
    if payload.len() != PAYLOAD_LEN || &payload[..2] != b"PT" {
        return Err(Rejected::Unknown);
    }
    let body = &payload[2..];

    // v1 and v2 differ only in the bytes before the temperature (MAC vs. gravity velocity),
    // so temp/gravity/battery sit at the same offsets in both.
    if !matches!(body[0], 1 | 2) {
        return Err(Rejected::Unknown);
    }
    let temp_raw = u16::from_be_bytes([body[7], body[8]]);
    let gravity_raw = f32::from_be_bytes([body[9], body[10], body[11], body[12]]);
    let battery_raw = i16::from_be_bytes([body[19], body[20]]);

    let gravity = gravity_raw / 1000.0;
    check_gravity(Reading {
        temp_c: temp_raw as f32 / 128.0 - 273.15,
        gravity,
        battery_pct: (battery_raw as f32 / 256.0).round().clamp(0.0, 100.0) as u8,
    })
}

/// The firmware 2.0 packet; `payload` is `FW2_LEN` bytes.
fn parse_fw2(payload: &[u8]) -> Result<Reading, Rejected> {
    let at = |i: usize| u16::from_be_bytes([payload[i], payload[i + 1]]);
    let (gravity, temp, battery) = (at(10), at(14), at(16));
    if gravity == u16::MAX || temp == 0x8000 || battery == u16::MAX {
        return Err(Rejected::Status);
    }
    check_gravity(Reading {
        temp_c: temp as i16 as f32 / 100.0,
        gravity: gravity as f32 / 10000.0,
        battery_pct: (battery as f32 / 100.0).round().clamp(0.0, 100.0) as u8,
    })
}

fn check_gravity(reading: Reading) -> Result<Reading, Rejected> {
    if !SG_PLAUSIBLE.contains(&reading.gravity) {
        return Err(Rejected::Gravity(reading));
    }
    Ok(reading)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    /// Synthetic packet: temp 20.5 C, SG 1.050, 85%.
    fn synthetic(version: u8) -> Vec<u8> {
        let mut p = b"PT".to_vec();
        p.push(version);
        if version == 1 {
            p.extend([1, 2, 3, 4, 5, 6]); // MAC
        } else {
            p.extend([0, 1]); // reserved, gravity_velocity_valid
            p.extend(12.5f32.to_be_bytes()); // gravity velocity
        }
        p.extend(37589u16.to_be_bytes());
        p.extend(1050.0f32.to_be_bytes());
        for _ in 0..3 {
            p.extend(16i16.to_be_bytes());
        }
        p.extend(21760i16.to_be_bytes());
        p
    }

    #[test]
    fn real_v2_packet_from_a_pill_in_water() {
        // Captured from a real Pill; RAPT Brew showed 24.6 C and SG 1.275 at the time.
        let r = parse(&hex("50540200014456c95a94bb449f9069022320ad360c5233")).unwrap();
        assert!((r.temp_c - 24.31).abs() < 0.01, "{}", r.temp_c);
        assert!((r.gravity - 1.2765).abs() < 0.0005, "{}", r.gravity);
        assert_eq!(r.battery_pct, 82);
    }

    #[test]
    fn real_v2_and_24_byte_packets_from_firmware_2_0_2_agree() {
        let v2 = parse(&hex("505402000140bba034934b44794dc73870fe37218c6400")).unwrap();
        let fw2 = parse(&hex("5054b7fce8c05d74740126f40c0408602710024a02000213")).unwrap();
        assert!((v2.gravity - fw2.gravity).abs() < 0.0005, "{} {}", v2.gravity, fw2.gravity);
        assert!((v2.temp_c - fw2.temp_c).abs() < 0.05, "{} {}", v2.temp_c, fw2.temp_c);
        assert_eq!((v2.battery_pct, fw2.battery_pct), (100, 100));
    }

    #[test]
    fn real_v2_packet_with_junk_gravity_is_rejected() {
        // First packet after waking: gravity decodes to 86.4, which is not a real reading.
        match parse(&hex("50540200014456c95a945347a8d169c39e040c04d8522d")) {
            Err(Rejected::Gravity(r)) => assert!((r.gravity - 86.4).abs() < 0.1, "{}", r.gravity),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn real_firmware_2_packet_from_a_floating_pill() {
        // RAPT Brew showed 0.998 SG and 70.5 F (21.4 C) at the time.
        let r = parse(&hex("5054b7fce8c05d74740127040c32085313997fff02000113")).unwrap();
        assert!((r.gravity - 0.9988).abs() < 1e-6, "{}", r.gravity);
        assert!((r.temp_c - 21.31).abs() < 0.001, "{}", r.temp_c);
        assert_eq!(r.battery_pct, 50);
    }

    #[test]
    fn firmware_2_packet_without_values_is_a_status_packet() {
        assert_eq!(parse(&hex("5054b7fce8c05d747401ffffffff8000ffff7fff02000111")), Err(Rejected::Status));
        assert_eq!(parse(b"PTdPillG1"), Err(Rejected::Status));
    }

    #[test]
    fn firmware_2_packet_with_impossible_gravity_is_rejected() {
        // Out of the water, before recalibrating: gravity decodes to 6.55.
        let got = parse(&hex("5054b7fce8c05d747401fffe411b092220107fff02000013"));
        assert!(matches!(got, Err(Rejected::Gravity(_))), "{got:?}");
    }

    #[test]
    fn firmware_2_temperature_is_signed() {
        let r = parse(&hex("5054b7fce8c05d74740127100c32ff9c13997fff02000113")).unwrap();
        assert!((r.temp_c + 1.0).abs() < 0.001, "{}", r.temp_c);
    }

    #[test]
    fn synthetic_v1_and_v2_decode_the_same_values() {
        for v in [1, 2] {
            let r = parse(&synthetic(v)).unwrap_or_else(|e| panic!("v{v} failed to parse: {e:?}"));
            assert!((r.temp_c - 20.514).abs() < 0.01);
            assert!((r.gravity - 1.050).abs() < 1e-6);
            assert_eq!(r.battery_pct, 85);
        }
    }

    #[test]
    fn rejects_unknown_version_wrong_prefix_and_wrong_length() {
        let mut bad_version = synthetic(2);
        bad_version[2] = 9;
        assert_eq!(parse(&bad_version), Err(Rejected::Unknown));

        let mut bad_prefix = synthetic(2);
        bad_prefix[0] = b'X';
        assert_eq!(parse(&bad_prefix), Err(Rejected::Unknown));

        assert_eq!(parse(&synthetic(2)[..22]), Err(Rejected::Unknown));
        let mut long = synthetic(2);
        long.extend([0, 0]); // one extra byte would be the status packet's length
        assert_eq!(parse(&long), Err(Rejected::Unknown));
        assert_eq!(parse(&[]), Err(Rejected::Unknown));
    }

    #[test]
    fn gravity_range_boundaries() {
        let with_sg = |sg: f32| {
            let mut p = synthetic(2);
            p[11..15].copy_from_slice(&(sg * 1000.0).to_be_bytes());
            parse(&p)
        };
        assert!(with_sg(1.000).is_ok());
        assert!(with_sg(0.95).is_ok());
        assert!(with_sg(1.25).is_ok());
        assert!(with_sg(0.5).is_err());
        assert!(with_sg(1.5).is_err());
        assert!(with_sg(86.4).is_err());
        assert!(with_sg(f32::NAN).is_err());
    }

    #[test]
    fn battery_is_clamped_to_a_percentage() {
        let with_battery = |raw: i16| {
            let mut p = synthetic(2);
            let n = p.len();
            p[n - 2..].copy_from_slice(&raw.to_be_bytes());
            parse(&p).unwrap().battery_pct
        };
        assert_eq!(with_battery(25600), 100);
        assert_eq!(with_battery(32767), 100);
        assert_eq!(with_battery(-5), 0);
        assert_eq!(with_battery(0), 0);
    }
}
