//! What the default output device is, read from CoreAudio without opening or changing anything. Playback logs it when
//! it changes (a reply that played into a device Toby could not hear left no trace on 21 Oct), and the wake cue asks
//! whether it is Bluetooth: any sound started on Bluetooth headphones makes macOS claim them back from Toby's iPhone
//! (22 Oct: the cue pulled his AirPods off a video 50 ms after each wake).

/// The default output device as playback finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputRoute {
    pub name: String,
    pub transport: Transport,
}
impl OutputRoute {
    /// AirPods are this Mac's active output (Toby, 14 Dec 23:43: replies prefer the device whose AirPods are the
    /// active output): a Bluetooth device whose name says AirPods. CoreAudio names no model, so the name is what
    /// tells (macOS names them "<Name>'s AirPods", "AirPods Pro"…); AirPods renamed without the word read as not
    /// AirPods, which keeps a reply where it came from rather than moving it.
    pub fn is_airpods(&self) -> bool {
        self.transport == Transport::Bluetooth && self.name.to_lowercase().contains("airpods")
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    BuiltIn,
    Usb,
    Bluetooth,
    Other,
    Unknown,
}
impl Transport {
    /// CoreAudio's `kAudioDevicePropertyTransportType` four-character code.
    pub fn from_code(code: u32) -> Self {
        match &code.to_be_bytes() {
            b"bltn" => Self::BuiltIn,
            b"usb " => Self::Usb,
            b"blue" | b"blea" => Self::Bluetooth,
            [0, 0, 0, 0] => Self::Unknown,
            _ => Self::Other,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::BuiltIn => "built-in",
            Self::Usb => "USB",
            Self::Bluetooth => "Bluetooth",
            Self::Other => "other",
            Self::Unknown => "unknown",
        }
    }
}

#[cfg(target_os = "macos")]
mod hal {
    use std::ffi::c_void;
    #[repr(C)]
    struct Address {
        selector: u32,
        scope: u32,
        element: u32,
    }
    #[link(name = "CoreAudio", kind = "framework")]
    unsafe extern "C" {
        fn AudioObjectGetPropertyData(
            object: u32,
            address: *const Address,
            qualifier_size: u32,
            qualifier: *const c_void,
            size: *mut u32,
            data: *mut c_void,
        ) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetCString(s: *const c_void, buffer: *mut i8, size: isize, encoding: u32) -> u8;
        fn CFRelease(object: *const c_void);
    }
    const fn code(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }
    const SYSTEM: u32 = 1;
    const GLOBAL: u32 = code(b"glob");
    const DEFAULT_OUTPUT: u32 = code(b"dOut");
    const TRANSPORT: u32 = code(b"tran");
    const NAME: u32 = code(b"lnam");
    const OUTPUT: u32 = code(b"outp");
    const ALIVE: u32 = code(b"livn");
    const LATENCY: u32 = code(b"ltnc");
    const SAFETY: u32 = code(b"saft");
    const BUFFER_FRAMES: u32 = code(b"fsiz");
    fn read<T: Copy + Default>(object: u32, selector: u32) -> Option<T> {
        read_in(object, selector, GLOBAL)
    }
    fn read_in<T: Copy + Default>(object: u32, selector: u32, scope: u32) -> Option<T> {
        let address = Address { selector, scope, element: 0 };
        let mut value = T::default();
        let mut size = std::mem::size_of::<T>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(object, &address, 0, std::ptr::null(), &mut size, (&mut value as *mut T).cast())
        };
        (status == 0).then_some(value)
    }
    fn name(device: u32) -> Option<String> {
        let address = Address { selector: NAME, scope: GLOBAL, element: 0 };
        let mut string: *const c_void = std::ptr::null();
        let mut size = std::mem::size_of::<*const c_void>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(device, &address, 0, std::ptr::null(), &mut size, (&mut string as *mut *const c_void).cast())
        };
        if status != 0 || string.is_null() {
            return None;
        }
        let mut buffer = [0i8; 256];
        let ok = unsafe { CFStringGetCString(string, buffer.as_mut_ptr(), buffer.len() as isize, 0x0800_0100) };
        unsafe { CFRelease(string) };
        (ok != 0).then(|| unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned())
    }
    pub(super) fn default_output_id() -> Option<u32> {
        read(SYSTEM, DEFAULT_OUTPUT).filter(|d: &u32| *d != 0)
    }
    pub(super) fn default_output() -> Option<super::OutputRoute> {
        output_route(default_output_id()?)
    }
    pub(super) fn output_route(device: u32) -> Option<super::OutputRoute> {
        Some(super::OutputRoute {
            name: name(device).unwrap_or_else(|| format!("device {device}")),
            transport: super::Transport::from_code(read::<u32>(device, TRANSPORT).unwrap_or(0)),
        })
    }
    pub(super) fn output_terminal(device: u32) -> Option<u32> {
        // kAudioDevicePropertyStreams, output scope only. Never select or activate a device.
        let streams = read_in::<[u32; 16]>(device, code(b"stm#"), OUTPUT)?;
        let first = streams.into_iter().find(|&stream| stream != 0)?;
        read(first, code(b"term"))
    }
    pub(super) fn alive(device: u32) -> bool {
        read::<u32>(device, ALIVE).is_some_and(|alive| alive != 0)
    }
    pub(super) fn output_latency_frames(device: u32) -> Option<u32> {
        let latency = read_in::<u32>(device, LATENCY, OUTPUT)?;
        let safety = read_in::<u32>(device, SAFETY, OUTPUT).unwrap_or(0);
        let buffer = read::<u32>(device, BUFFER_FRAMES).unwrap_or(0);
        Some(latency.saturating_add(safety).saturating_add(buffer))
    }
}

fn headphones(route: &OutputRoute, terminal: Option<u32>) -> bool {
    if route.transport != Transport::Bluetooth { return false; }
    if route.is_airpods() { return true; }
    match &terminal.unwrap_or_default().to_be_bytes() {
        b"hdph" => true,
        b"spkr" | b"rspk" | b"line" => false,
        _ => {
            // Some drivers expose only a generic terminal. Do not equate A2DP with headphones.
            let name = route.name.to_lowercase();
            ["headphone", "headset", "earbud", "earphone", "powerbeats", "beats fit pro", "beats studio buds"]
                .iter().any(|hint| name.contains(hint))
        }
    }
}

/// Read the output stream of the same device that the caller will pin for playback.
pub fn bluetooth_headphones(device: u32) -> bool {
    let Some(route) = output_route(device) else { return false };
    if route.transport != Transport::Bluetooth { return false; }
    #[cfg(target_os = "macos")]
    let terminal = hal::output_terminal(device);
    #[cfg(not(target_os = "macos"))]
    let terminal = None;
    headphones(&route, terminal)
}

/// Device `device` (a CoreAudio ID) as playback names it (its name falls back to its number). Read-only.
pub fn output_route(device: u32) -> Option<OutputRoute> {
    #[cfg(target_os = "macos")]
    {
        hal::output_route(device)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device;
        None
    }
}
/// Device `device` is connected and running (`kAudioDevicePropertyDeviceIsAlive`); false when gone or unknown.
pub fn device_alive(device: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        hal::alive(device)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device;
        false
    }
}
/// Frames between a render callback and the sound leaving `device`: its output latency, safety offset and buffer.
pub(crate) fn output_latency_frames(device: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        hal::output_latency_frames(device)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = device;
        None
    }
}

/// The current default output device, or `None` when there is none or CoreAudio cannot say. Read-only.
pub fn default_output() -> Option<OutputRoute> {
    #[cfg(target_os = "macos")]
    {
        hal::default_output()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
/// CoreAudio's ID of the current default output device, `None` when there is none or CoreAudio cannot say. One
/// property read, cheap enough for playback to poll while a reply plays: a new ID means the route moved (AirPods
/// connected or dropped, Toby picked another output), and the reply follows it.
pub fn default_output_id() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        hal::default_output_id()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}
/// The default output is Bluetooth headphones (or a speaker): a sound started there claims them for this Mac.
pub fn default_output_is_bluetooth() -> bool {
    default_output().is_some_and(|route| route.transport == Transport::Bluetooth)
}

/// AirPods are the default output now (`OutputRoute::is_airpods`); false when there is none or CoreAudio cannot say.
pub fn default_output_is_airpods() -> bool {
    default_output().is_some_and(|route| route.is_airpods())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_bluetooth_airpods_are_airpods() {
        let route = |name: &str, transport| OutputRoute { name: name.into(), transport };
        assert!(route("Toby's AirPods Pro", Transport::Bluetooth).is_airpods());
        assert!(route("AIRPODS MAX", Transport::Bluetooth).is_airpods());
        assert!(!route("MacBook Pro Speakers", Transport::BuiltIn).is_airpods());
        assert!(!route("Beats Studio", Transport::Bluetooth).is_airpods());
        assert!(!route("AirPods (virtual)", Transport::Other).is_airpods(), "the word alone is not enough");
    }
    #[test]
    fn bluetooth_transport_alone_does_not_move_private_speech_to_a_room_speaker() {
        let eligible = |name: &str, code: &[u8; 4]| headphones(
            &OutputRoute { name: name.into(), transport: Transport::Bluetooth }, Some(u32::from_be_bytes(*code)));
        assert!(eligible("Renamed", b"hdph"));
        assert!(eligible("AirPods Pro", b"unkn"));
        assert!(eligible("Bluetooth Headphones", b"unkn"));
        assert!(!eligible("Living room", b"spkr"));
        assert!(!eligible("Car", b"unkn"));
        assert!(!headphones(&OutputRoute { name: "Headphones".into(), transport: Transport::Usb }, None));
    }
    #[test]
    fn transport_codes_map_to_kinds() {
        let code = |s: &[u8; 4]| u32::from_be_bytes(*s);
        assert_eq!(Transport::from_code(code(b"blue")), Transport::Bluetooth);
        assert_eq!(Transport::from_code(code(b"blea")), Transport::Bluetooth);
        assert_eq!(Transport::from_code(code(b"usb ")), Transport::Usb);
        assert_eq!(Transport::from_code(code(b"bltn")), Transport::BuiltIn);
        assert_eq!(Transport::from_code(code(b"virt")), Transport::Other);
        assert_eq!(Transport::from_code(0), Transport::Unknown);
    }
}
