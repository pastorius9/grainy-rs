//! Reads the operating system's Caps Lock toggle state for Lightroom-style Auto-Advance culling.
//!
//! Only this small module touches platform FFI (`user32` on Windows and `CoreGraphics` on macOS,
//! both already linked by `build.rs`).

#[cfg(windows)]
mod platform {
    const VK_CAPITAL: i32 = 0x14;

    extern "system" {
        fn GetKeyState(n_virt_key: i32) -> i16;
    }

    pub fn is_on() -> bool {
        // SAFETY: `GetKeyState` is a standard Win32 query with no pointer arguments or side effects.
        (unsafe { GetKeyState(VK_CAPITAL) } & 1) != 0
    }
}

#[cfg(target_os = "macos")]
mod platform {
    const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
    const K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT: u64 = 0x0001_0000;

    extern "C" {
        fn CGEventSourceFlagsState(state_id: i32) -> u64;
    }

    pub fn is_on() -> bool {
        // SAFETY: `CGEventSourceFlagsState` is a pure CoreGraphics modifier-flag query.
        (unsafe { CGEventSourceFlagsState(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE) }
            & K_CG_EVENT_FLAG_MASK_ALPHA_SHIFT)
            != 0
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    pub fn is_on() -> bool {
        false
    }
}

/// Returns whether Caps Lock is currently toggled on.
pub fn is_on() -> bool {
    platform::is_on()
}
