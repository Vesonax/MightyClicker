use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MAPVK_VK_TO_VSC_EX,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
};

use crate::keys::Vk;

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const SELF_MAGIC: usize = 0x4D49_4748_5459_0001; // "MIGHTY" + version nibble

const KEY_QUEUE_CAP: usize = 1024;

#[derive(Clone, Copy)]
pub struct KeyCmd {
    pub vk: u32,
    pub down: bool,
}

/// Single-producer / single-consumer bounded queue of key transitions (hook thread ->
/// input-sender thread). Never allocates and never locks, so hook callbacks stay O(1).
pub struct KeyQueue {
    cells: Box<[UnsafeCell<KeyCmd>]>,
    head: AtomicUsize,
    tail: AtomicUsize,
}

unsafe impl Sync for KeyQueue {}
unsafe impl Send for KeyQueue {}

impl KeyQueue {
    pub fn new() -> Self {
        let mut v = Vec::with_capacity(KEY_QUEUE_CAP);
        for _ in 0..KEY_QUEUE_CAP {
            v.push(UnsafeCell::new(KeyCmd { vk: 0, down: false }));
        }
        Self {
            cells: v.into_boxed_slice(),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn push(&self, vk: u32, down: bool) -> bool {
        let h = self.head.load(Ordering::Relaxed);
        let t = self.tail.load(Ordering::Acquire);
        if h.wrapping_sub(t) >= KEY_QUEUE_CAP {
            return false;
        }
        unsafe { *self.cells[h % KEY_QUEUE_CAP].get() = KeyCmd { vk, down } };
        self.head.store(h.wrapping_add(1), Ordering::Release);
        true
    }

    pub fn pop(&self) -> Option<KeyCmd> {
        let t = self.tail.load(Ordering::Relaxed);
        let h = self.head.load(Ordering::Acquire);
        if t == h {
            return None;
        }
        let cmd = unsafe { *self.cells[t % KEY_QUEUE_CAP].get() };
        self.tail.store(t.wrapping_add(1), Ordering::Release);
        Some(cmd)
    }
}
pub const TEST_MAGIC: usize = 0x4D43_5445_5354_0001; // "MCTEST" + version nibble (test stand only)

#[inline]
fn mouse(flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SELF_MAGIC,
            },
        },
    }
}

/// One complete left click (down + up) as a single atomic `SendInput` batch.
/// Returns the number of events actually accepted (2 = ok).
#[inline]
pub fn send_click() -> u32 {
    let inputs = [mouse(MOUSEEVENTF_LEFTDOWN), mouse(MOUSEEVENTF_LEFTUP)];
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) }
}

/// Synthetic key event. Uses the virtual key for the message and the mapped scan code
/// so that both window messages and raw input carry consistent data.
#[inline]
fn key_input(vk: Vk, down: bool) -> INPUT {
    let sc = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) };
    let sc_ex = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
    let mut flags = 0u32;
    if sc_ex & 0xFF00 != 0 {
        flags |= KEYEVENTF_EXTENDEDKEY.0;
    }
    if !down {
        flags |= KEYEVENTF_KEYUP.0;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk as u16),
                wScan: sc as u16,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: SELF_MAGIC,
            },
        },
    }
}

pub fn send_key(vk: Vk, down: bool) -> u32 {
    unsafe { SendInput(&[key_input(vk, down)], size_of::<INPUT>() as i32) }
}

pub fn send_dash() -> bool {
    let events = [
        key_input(crate::keys::VK_Q, true),
        key_input(crate::keys::VK_Q, false),
    ];
    match unsafe { SendInput(&events, size_of::<INPUT>() as i32) } {
        2 => true,
        1 => send_key(crate::keys::VK_Q, false) == 1,
        _ => false,
    }
}
