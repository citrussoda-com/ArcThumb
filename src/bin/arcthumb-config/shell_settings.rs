//! Explorer's "Always show icons, never thumbnails" folder option.
//!
//! Goes through `SHGetSetSettings` rather than the registry, so open
//! Explorer windows hear about a change.

use windows::Win32::UI::Shell::{SHELLSTATEA, SHGetSetSettings, SSF_ICONSONLY};

/// `fIconsOnly`, the fifth flag of the second group in `SHELLSTATE`.
const ICONS_ONLY_BIT: i32 = 1 << 4;

pub fn icons_only() -> bool {
    let mut state = SHELLSTATEA::default();
    unsafe { SHGetSetSettings(Some(&mut state), SSF_ICONSONLY, false) };
    state._bitfield2 & ICONS_ONLY_BIT != 0
}

/// Returns `true` if the option now has the wanted value.
pub fn set_icons_only(on: bool) -> bool {
    let mut state = SHELLSTATEA::default();
    if on {
        state._bitfield2 |= ICONS_ONLY_BIT;
    }
    unsafe { SHGetSetSettings(Some(&mut state), SSF_ICONSONLY, true) };
    icons_only() == on
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "changes a folder option; run by e2e.yml"]
    fn folder_option_can_be_switched_and_read_back() {
        let before = icons_only();
        assert!(set_icons_only(!before));
        assert_eq!(icons_only(), !before);
        assert!(set_icons_only(before));
    }
}
