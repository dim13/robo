//! Data blocks of the original ROM (see `docs/cc100/assets/README.md`). Multi-byte values are
//! big-endian. ROM addresses are kept so that pointers found in RAM tables can be resolved.

/// GP-GL job played by `demo_run`. ROM 0x0DB9A.
pub static DEMO_JOB: &[u8] = include_bytes!("../assets/demo_job.plt");
/// 12 NUL-terminated canned replies for dump mode. ROM 0x266BA.
pub static DUMP_REPLIES: &[u8] = include_bytes!("../assets/dump_replies.bin");
pub const DUMP_REPLIES_ADDR: u32 = 0x266ba;
/// Stroke font. ROM 0x26794.
pub static FONT: &[u8] = include_bytes!("../assets/font.bin");
pub const FONT_ADDR: u32 = 0x26794;
/// IEEE 1284 device ID (u16 length, text, NUL). ROM 0x28C98.
pub static IEEE1284_ID: &[u8] = include_bytes!("../assets/ieee1284_id.bin");
/// `FG` reply. ROM 0x28CEC.
pub static VERSION: &[u8; 9] = b"V2.30    ";
/// Steps (0.005 mm) per user unit. ROM 0x28D28.
pub static STEP_TABLE: [u8; 4] = [20, 10, 5, 2];
/// `FI` test plot polylines (s16 pairs). ROM 0x28D6C.
pub static FI_TABLES: &[u8] = include_bytes!("../assets/fi_tables.bin");
pub const FI_TABLES_ADDR: u32 = 0x28d6c;
/// atan(i/128) in 0.1 degree, 129 u16. ROM 0x28DE2.
pub static ATAN_TABLE: &[u8] = include_bytes!("../assets/atan_table.bin");
/// Axis-correction test pattern. ROM 0x28F28.
pub static AXIS_PATTERN: &[u8] = include_bytes!("../assets/axis_pattern.bin");
/// Motion initialisation table, copied to RAM 0xFFBBD8. ROM 0x28FD2.
pub static MOTION_TABLE: &[u8] = include_bytes!("../assets/motion_table.bin");
/// Line type patterns, set A then set B. ROM 0x2901A.
pub static LINETYPES: &[u8] = include_bytes!("../assets/linetypes.bin");
pub const LINETYPES_ADDR: u32 = 0x2901a;
/// USB descriptors. ROM 0x29166.
pub static USB_DESCRIPTORS: &[u8] = include_bytes!("../assets/usb_descriptors.bin");
pub const USB_DESCRIPTORS_ADDR: u32 = 0x29166;
/// `.data` image, copied to RAM 0xFFC230 at reset.
pub static INIT_DATA: &[u8] = include_bytes!("../assets/init_data.bin");
pub const INIT_DATA_ADDR: u32 = 0xffc230;

/// Big-endian u16 at byte offset `o`.
pub fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

/// Big-endian u32 at byte offset `o`.
pub fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// The u32 the `.data` image places at RAM address `addr` (0xFFC230..0xFFC4CC).
pub fn init_u32(addr: u32) -> u32 {
    be32(INIT_DATA, (addr - INIT_DATA_ADDR) as usize)
}
