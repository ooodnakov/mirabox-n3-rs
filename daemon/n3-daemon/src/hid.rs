//! Direct Win32 HID transport & protocol driver for MiraBox/FHOOU StreamDock N3 V2 (6602:1002).
//!
//! Uses shared Win32 HID handles (`FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_FLAG_OVERLAPPED`)
//! so `scripts/n3_hwkey.py` and other utilities can coexist while the daemon is running.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, WaitForSingleObject, INFINITE,
};

pub const N3_VID: u16 = 0x6602;
pub const N3_PID: u16 = 0x1002;
pub const N3_USAGE_PAGE: u16 = 0xFFA0;
pub const N3_USAGE: u16 = 0x0001;

pub const OUT_REPORT_LEN: usize = 1025; // 1B report ID (0x00) + 1024B payload
pub const IN_REPORT_LEN: usize = 513; // 1B report ID (0x00) + 512B payload

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    /// LCD keys 0..6, bottom physical keys 6..9
    KeyDown(u8),
    KeyUp(u8),
    /// Encoders 0=Left, 1=Middle(Top), 2=Right
    EncoderDown(u8),
    EncoderUp(u8),
    /// Encoder index (0..3) and direction (-1 CCW, +1 CW)
    EncoderTwist(u8, i8),
}

/// Decode a raw 513-byte (or 512-byte without report ID) HID IN packet from N3 V2/V3 firmware.
///
/// Format:
/// - With report ID byte (`len == 513`, `buf[0] == 0x00`): payload starts at `buf[1..]`
/// - Payload bytes: `b"ACK\0\0OK\0\0"`, `payload[9] = code`, `payload[10] = state (1=down, 0=up)`
pub fn parse_input_packet(raw: &[u8]) -> Option<DeviceEvent> {
    let payload = if raw.len() >= IN_REPORT_LEN && raw[0] == 0x00 {
        &raw[1..]
    } else if raw.len() >= 11 {
        raw
    } else {
        return None;
    };

    if payload.len() < 11 || !payload.starts_with(b"ACK\0\0OK") {
        return None;
    }

    let code = payload[9];
    let state = payload[10];
    decode_input_code(code, state)
}

/// Map N3 V2/V3 firmware event code + state byte to a strongly typed [`DeviceEvent`].
pub fn decode_input_code(code: u8, state: u8) -> Option<DeviceEvent> {
    match code {
        // 6 LCD keys (1..=6 -> 0..=5)
        1..=6 => {
            let idx = code - 1;
            Some(if state != 0 {
                DeviceEvent::KeyDown(idx)
            } else {
                DeviceEvent::KeyUp(idx)
            })
        }
        // 3 bottom physical buttons without displays (0x25->6, 0x30->7, 0x31->8)
        0x25 => Some(if state != 0 {
            DeviceEvent::KeyDown(6)
        } else {
            DeviceEvent::KeyUp(6)
        }),
        0x30 => Some(if state != 0 {
            DeviceEvent::KeyDown(7)
        } else {
            DeviceEvent::KeyUp(7)
        }),
        0x31 => Some(if state != 0 {
            DeviceEvent::KeyDown(8)
        } else {
            DeviceEvent::KeyUp(8)
        }),
        // 3 encoder push buttons: Left=0x33, Top/Mid=0x35, Right=0x34
        0x33 => Some(if state != 0 {
            DeviceEvent::EncoderDown(0)
        } else {
            DeviceEvent::EncoderUp(0)
        }),
        0x35 => Some(if state != 0 {
            DeviceEvent::EncoderDown(1)
        } else {
            DeviceEvent::EncoderUp(1)
        }),
        0x34 => Some(if state != 0 {
            DeviceEvent::EncoderDown(2)
        } else {
            DeviceEvent::EncoderUp(2)
        }),
        // 3 rotary encoders: Left=0x90/91, Top/Mid=0x50/51, Right=0x60/61
        0x90 => Some(DeviceEvent::EncoderTwist(0, -1)),
        0x91 => Some(DeviceEvent::EncoderTwist(0, 1)),
        0x50 => Some(DeviceEvent::EncoderTwist(1, -1)),
        0x51 => Some(DeviceEvent::EncoderTwist(1, 1)),
        0x60 => Some(DeviceEvent::EncoderTwist(2, -1)),
        0x61 => Some(DeviceEvent::EncoderTwist(2, 1)),
        _ => None,
    }
}

/// Build a 1025-byte `CRT` command report (leading 0x00 report ID + zero-padded payload).
pub fn build_crt_report(cmd: &[u8]) -> [u8; OUT_REPORT_LEN] {
    let mut buf = [0u8; OUT_REPORT_LEN];
    let n = cmd.len().min(OUT_REPORT_LEN - 1);
    buf[1..1 + n].copy_from_slice(&cmd[..n]);
    buf
}

/// Build `CRT\0\0BAT\0\0<len_hi><len_lo><key_1based>` header report.
pub fn build_bat_header(key_0based: u8, jpeg_len: usize) -> [u8; OUT_REPORT_LEN] {
    let len_hi = ((jpeg_len >> 8) & 0xFF) as u8;
    let len_lo = (jpeg_len & 0xFF) as u8;
    build_crt_report(&[
        b'C',
        b'R',
        b'T',
        0x00,
        0x00,
        b'B',
        b'A',
        b'T',
        0x00,
        0x00,
        len_hi,
        len_lo,
        key_0based + 1,
    ])
}

/// Build `CRT\0\0KEY\0\0<8-byte boot keyboard report>` for V3 firmware EP2 hardware keyboard.
#[allow(dead_code)]
pub fn build_crt_key_report(kbd8: [u8; 8]) -> [u8; OUT_REPORT_LEN] {
    let mut cmd = [0u8; 18];
    cmd[0..3].copy_from_slice(b"CRT");
    cmd[5..8].copy_from_slice(b"KEY");
    cmd[10..18].copy_from_slice(&kbd8);
    build_crt_report(&cmd)
}

/// Find the Win32 HID device interface path for StreamDock N3 `MI_00` (`6602:1002`, `UP=FFA0`, `U=0001`).
pub fn find_n3_device_path() -> Option<Vec<u16>> {
    unsafe {
        let mut hid_guid = std::mem::zeroed();
        HidD_GetHidGuid(&mut hid_guid);

        let dev_info = SetupDiGetClassDevsW(
            &hid_guid,
            ptr::null(),
            ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if dev_info == INVALID_HANDLE_VALUE as isize || dev_info == 0 {
            return None;
        }

        let mut index: u32 = 0;
        let mut found: Option<Vec<u16>> = None;

        loop {
            let mut iface_data: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
            iface_data.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(
                dev_info,
                ptr::null(),
                &hid_guid,
                index,
                &mut iface_data,
            ) == 0
            {
                break;
            }
            index += 1;

            let mut required_size: u32 = 0;
            SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                ptr::null_mut(),
                0,
                &mut required_size,
                ptr::null_mut(),
            );
            let detail_hdr_size = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            if (required_size as usize) < detail_hdr_size {
                continue;
            }

            // Allocate a 4-byte-aligned buffer for SP_DEVICE_INTERFACE_DETAIL_DATA_W
            let words = (required_size as usize).div_ceil(std::mem::size_of::<u32>());
            let mut detail_buf = vec![0u32; words];
            let detail = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = detail_hdr_size as u32;

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                detail,
                required_size,
                ptr::null_mut(),
                ptr::null_mut(),
            ) == 0
            {
                continue;
            }

            // Bounded NUL-terminated wide path extraction starting at DevicePath[0]
            let path_ptr = ptr::addr_of!((*detail).DevicePath) as *const u16;
            let path_offset = (path_ptr as usize).saturating_sub(detail as usize);
            let max_u16 = (required_size as usize).saturating_sub(path_offset) / 2;
            let raw_slice = std::slice::from_raw_parts(path_ptr, max_u16);
            let len = raw_slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
            let mut wide = Vec::with_capacity(len + 1);
            wide.extend_from_slice(&raw_slice[..len]);
            wide.push(0);

            // Fast pre-filter by path string before opening
            let path_str = OsString::from_wide(&wide[..len])
                .to_string_lossy()
                .to_ascii_lowercase();
            if !path_str.contains("vid_6602") || !path_str.contains("pid_1002") {
                continue;
            }

            // Probe HID attributes & usage page
            let h = CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE || h.is_null() {
                continue;
            }

            let mut attrs: HIDD_ATTRIBUTES = std::mem::zeroed();
            attrs.Size = std::mem::size_of::<HIDD_ATTRIBUTES>() as u32;
            let attrs_ok = HidD_GetAttributes(h, &mut attrs);

            let mut caps_ok = false;
            if attrs_ok && attrs.VendorID == N3_VID && attrs.ProductID == N3_PID {
                let mut preparsed = 0isize;
                if HidD_GetPreparsedData(h, &mut preparsed) {
                    let mut caps: HIDP_CAPS = std::mem::zeroed();
                    if HidP_GetCaps(preparsed, &mut caps) >= 0
                        && caps.UsagePage == N3_USAGE_PAGE
                        && caps.Usage == N3_USAGE
                        && caps.OutputReportByteLength as usize == OUT_REPORT_LEN
                    {
                        caps_ok = true;
                    }
                    HidD_FreePreparsedData(preparsed);
                }
            }

            CloseHandle(h);
            if caps_ok {
                found = Some(wide);
                break;
            }
        }

        SetupDiDestroyDeviceInfoList(dev_info);
        found
    }
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

/// Thread-safe handle to a connected StreamDock N3 HID device.
pub struct N3Device {
    handle: SendHandle,
    write_lock: Mutex<()>,
    write_event: SendHandle,
    read_event: SendHandle,
    closed: AtomicBool,
}

impl N3Device {
    pub fn open() -> Result<Arc<Self>, String> {
        let wide_path = find_n3_device_path().ok_or_else(|| "StreamDock N3 not found".to_string())?;
        unsafe {
            let handle = CreateFileW(
                wide_path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err(format!("CreateFileW failed: err={}", GetLastError()));
            }
            let write_event = CreateEventW(ptr::null(), 1, 0, ptr::null());
            let read_event = CreateEventW(ptr::null(), 1, 0, ptr::null());
            if write_event.is_null() || read_event.is_null() {
                if !write_event.is_null() {
                    CloseHandle(write_event);
                }
                if !read_event.is_null() {
                    CloseHandle(read_event);
                }
                CloseHandle(handle);
                return Err("CreateEventW failed".to_string());
            }

            Ok(Arc::new(Self {
                handle: SendHandle(handle),
                write_lock: Mutex::new(()),
                write_event: SendHandle(write_event),
                read_event: SendHandle(read_event),
                closed: AtomicBool::new(false),
            }))
        }
    }

    pub fn cancel_io(&self) {
        self.closed.store(true, Ordering::SeqCst);
        unsafe {
            CancelIoEx(self.handle.0, ptr::null());
        }
    }

    fn write_report_locked(&self, report: &[u8; OUT_REPORT_LEN]) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("device closed".into());
        }
        unsafe {
            ResetEvent(self.write_event.0);
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = self.write_event.0;
            let mut written: u32 = 0;

            let ok = WriteFile(
                self.handle.0,
                report.as_ptr(),
                OUT_REPORT_LEN as u32,
                &mut written,
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return Err(format!("WriteFile failed: err={err}"));
                }
                let wait = WaitForSingleObject(self.write_event.0, 2000);
                if wait != WAIT_OBJECT_0 {
                    CancelIoEx(self.handle.0, &ov);
                    let mut dummy: u32 = 0;
                    let _ = GetOverlappedResult(self.handle.0, &ov, &mut dummy, 1);
                    return Err(format!("WriteFile timeout/wait={wait}"));
                }
                if GetOverlappedResult(self.handle.0, &ov, &mut written, 0) == 0 {
                    return Err(format!("WriteFile GetOverlappedResult err={}", GetLastError()));
                }
            }
            Ok(())
        }
    }

    pub fn write_report(&self, report: &[u8; OUT_REPORT_LEN]) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.write_report_locked(report)
    }

    pub fn init_display(&self, brightness: u8) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        // Wake / display enable (`CRT DIS`)
        self.write_report_locked(&build_crt_report(&[
            b'C', b'R', b'T', 0x00, 0x00, b'D', b'I', b'S',
        ]))?;
        // Set brightness (`CRT LIG`)
        self.write_report_locked(&build_crt_report(&[
            b'C',
            b'R',
            b'T',
            0x00,
            0x00,
            b'L',
            b'I',
            b'G',
            0x00,
            0x00,
            brightness.min(100),
        ]))?;
        // Clear all keys (`CRT CLE FF`) + commit (`CRT STP`)
        self.write_report_locked(&build_crt_report(&[
            b'C', b'R', b'T', 0x00, 0x00, b'C', b'L', b'E', 0x00, 0x00, 0x00, 0xFF,
        ]))?;
        self.write_report_locked(&build_crt_report(&[
            b'C', b'R', b'T', 0x00, 0x00, b'S', b'T', b'P',
        ]))?;
        Ok(())
    }

    pub fn set_brightness(&self, percent: u8) -> Result<(), String> {
        self.write_report(&build_crt_report(&[
            b'C',
            b'R',
            b'T',
            0x00,
            0x00,
            b'L',
            b'I',
            b'G',
            0x00,
            0x00,
            percent.min(100),
        ]))
    }

    pub fn sleep(&self) -> Result<(), String> {
        self.write_report(&build_crt_report(&[
            b'C', b'R', b'T', 0x00, 0x00, b'H', b'A', b'N',
        ]))
    }

    pub fn wake(&self, brightness: u8) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.write_report_locked(&build_crt_report(&[
            b'C', b'R', b'T', 0x00, 0x00, b'D', b'I', b'S',
        ]))?;
        self.write_report_locked(&build_crt_report(&[
            b'C',
            b'R',
            b'T',
            0x00,
            0x00,
            b'L',
            b'I',
            b'G',
            0x00,
            0x00,
            brightness.min(100),
        ]))
    }

    /// Upload a batch of `(key_idx 0..6, jpeg_bytes)` and commit with a single `CRT STP`.
    pub fn upload_keys_and_flush(&self, updates: &[(u8, &[u8])]) -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        for &(key_idx, jpeg) in updates {
            let hdr = build_bat_header(key_idx, jpeg.len());
            self.write_report_locked(&hdr)?;
            let mut chunk_report = [0u8; OUT_REPORT_LEN];
            for chunk in jpeg.chunks(OUT_REPORT_LEN - 1) {
                chunk_report.fill(0);
                chunk_report[1..1 + chunk.len()].copy_from_slice(chunk);
                self.write_report_locked(&chunk_report)?;
            }
        }
        self.write_report_locked(&build_crt_report(&[
            b'C', b'R', b'T', 0x00, 0x00, b'S', b'T', b'P',
        ]))
    }

    /// Blocking overlapped read with timeout.
    /// Returns `Ok(Some(event))`, `Ok(None)` on timeout/unknown packet, or `Err(...)` on disconnect.
    pub fn read_event(&self, timeout: Duration) -> Result<Option<DeviceEvent>, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("device closed".into());
        }
        let mut buf = [0u8; IN_REPORT_LEN];
        unsafe {
            ResetEvent(self.read_event.0);
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = self.read_event.0;
            let mut read_len: u32 = 0;

            let ok = ReadFile(
                self.handle.0,
                buf.as_mut_ptr(),
                IN_REPORT_LEN as u32,
                &mut read_len,
                &mut ov,
            );
            if ok == 0 {
                let err = GetLastError();
                if err != ERROR_IO_PENDING {
                    return Err(format!("ReadFile failed: err={err}"));
                }
                let ms = timeout.as_millis().min(INFINITE as u128 - 1) as u32;
                let wait = WaitForSingleObject(self.read_event.0, ms);
                if wait == WAIT_TIMEOUT {
                    CancelIoEx(self.handle.0, &ov);
                    let mut dummy: u32 = 0;
                    let _ = GetOverlappedResult(self.handle.0, &ov, &mut dummy, 1);
                    return Ok(None);
                }
                if wait != WAIT_OBJECT_0 {
                    CancelIoEx(self.handle.0, &ov);
                    let mut dummy: u32 = 0;
                    let _ = GetOverlappedResult(self.handle.0, &ov, &mut dummy, 1);
                    return Err(format!("ReadFile wait={wait}"));
                }
                if GetOverlappedResult(self.handle.0, &ov, &mut read_len, 0) == 0 {
                    return Err(format!("ReadFile GetOverlappedResult err={}", GetLastError()));
                }
            }
            if read_len == 0 {
                return Ok(None);
            }
            Ok(parse_input_packet(&buf[..read_len as usize]))
        }
    }
}

impl Drop for N3Device {
    fn drop(&mut self) {
        self.cancel_io();
        unsafe {
            CloseHandle(self.write_event.0);
            CloseHandle(self.read_event.0);
            CloseHandle(self.handle.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_n3_inputs() {
        // LCD keys 1..=6 -> 0..=5 with real Down/Up state
        assert_eq!(decode_input_code(1, 1), Some(DeviceEvent::KeyDown(0)));
        assert_eq!(decode_input_code(1, 0), Some(DeviceEvent::KeyUp(0)));
        assert_eq!(decode_input_code(6, 1), Some(DeviceEvent::KeyDown(5)));
        assert_eq!(decode_input_code(6, 0), Some(DeviceEvent::KeyUp(5)));

        // Bottom physical keys
        assert_eq!(decode_input_code(0x25, 1), Some(DeviceEvent::KeyDown(6)));
        assert_eq!(decode_input_code(0x30, 1), Some(DeviceEvent::KeyDown(7)));
        assert_eq!(decode_input_code(0x31, 0), Some(DeviceEvent::KeyUp(8)));

        // Encoder presses
        assert_eq!(decode_input_code(0x33, 1), Some(DeviceEvent::EncoderDown(0)));
        assert_eq!(decode_input_code(0x35, 1), Some(DeviceEvent::EncoderDown(1)));
        assert_eq!(decode_input_code(0x34, 0), Some(DeviceEvent::EncoderUp(2)));

        // Encoder twists
        assert_eq!(decode_input_code(0x90, 0), Some(DeviceEvent::EncoderTwist(0, -1)));
        assert_eq!(decode_input_code(0x91, 0), Some(DeviceEvent::EncoderTwist(0, 1)));
        assert_eq!(decode_input_code(0x50, 0), Some(DeviceEvent::EncoderTwist(1, -1)));
        assert_eq!(decode_input_code(0x51, 0), Some(DeviceEvent::EncoderTwist(1, 1)));
        assert_eq!(decode_input_code(0x60, 0), Some(DeviceEvent::EncoderTwist(2, -1)));
        assert_eq!(decode_input_code(0x61, 0), Some(DeviceEvent::EncoderTwist(2, 1)));
    }

    #[test]
    fn parses_513_byte_hid_in_report() {
        let mut raw = [0u8; IN_REPORT_LEN];
        raw[1..8].copy_from_slice(b"ACK\0\0OK");
        raw[1 + 9] = 3;
        raw[1 + 10] = 1;
        assert_eq!(parse_input_packet(&raw), Some(DeviceEvent::KeyDown(2)));
    }

    #[test]
    fn builds_bat_and_crt_key_headers() {
        let bat = build_bat_header(2, 0x1234);
        assert_eq!(bat[0], 0x00);
        assert_eq!(&bat[1..4], b"CRT");
        assert_eq!(&bat[6..9], b"BAT");
        assert_eq!(bat[11], 0x12);
        assert_eq!(bat[12], 0x34);
        assert_eq!(bat[13], 3); // 1-based key index

        let key = build_crt_key_report([0x03, 0x00, 0x29, 0, 0, 0, 0, 0]);
        assert_eq!(&key[1..4], b"CRT");
        assert_eq!(&key[6..9], b"KEY");
        assert_eq!(&key[11..19], &[0x03, 0x00, 0x29, 0, 0, 0, 0, 0]);
    }
}
