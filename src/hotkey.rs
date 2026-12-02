//! Hotkey string parsing into RegisterHotKey arguments.

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    /// RegisterHotKey fsModifiers, always including MOD_NOREPEAT.
    pub modifiers: u32,
    pub vk: u32,
    /// The combo counts as held while every group has at least one VK down.
    pub held_groups: Vec<Vec<u32>>,
}

fn modifier_flag(name: &str) -> Option<u32> {
    Some(match name {
        "alt" | "left alt" | "right alt" => MOD_ALT,
        "ctrl" | "control" | "left ctrl" | "right ctrl" => MOD_CONTROL,
        "shift" | "left shift" | "right shift" => MOD_SHIFT,
        "win" | "windows" | "left windows" | "right windows" => MOD_WIN,
        _ => return None,
    })
}

// Generic VKs report down for either side, matching RegisterHotKey's
// side-agnostic modifiers. The Windows key has no generic VK.
fn modifier_vks(flag: u32) -> Vec<u32> {
    match flag {
        MOD_ALT => vec![0x12],
        MOD_CONTROL => vec![0x11],
        MOD_SHIFT => vec![0x10],
        _ => vec![0x5B, 0x5C],
    }
}

fn key_vk(name: &str) -> Option<u32> {
    let named = match name {
        "space" => 0x20,
        "enter" => 0x0D,
        "tab" => 0x09,
        "escape" | "esc" => 0x1B,
        "backspace" => 0x08,
        "delete" => 0x2E,
        "insert" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "page up" => 0x21,
        "page down" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "caps lock" => 0x14,
        "num lock" => 0x90,
        "scroll lock" => 0x91,
        "print screen" => 0x2C,
        "pause" => 0x13,
        "\\" => 0xDC,
        "`" => 0xC0,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x6F + n);
        }
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_lowercase() => Some(c.to_ascii_uppercase() as u32),
        (Some(c), None) if c.is_ascii_digit() => Some(c as u32),
        _ => None,
    }
}

/// Parse e.g. "alt+f" or "ctrl+shift+f9". The last part must be a
/// non-modifier key; everything before it must be a modifier.
pub fn parse(spec: &str) -> Result<Hotkey, String> {
    let parts: Vec<String> = spec
        .split('+')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let (key, mods) = parts.split_last().ok_or("hotkey is empty")?;
    if modifier_flag(key).is_some() {
        return Err(format!(
            "'{spec}': a modifier alone cannot be a hotkey; end with a normal key (e.g. alt+f, f9)"
        ));
    }
    let vk = key_vk(key).ok_or_else(|| format!("'{spec}': unknown key '{key}'"))?;
    let mut modifiers = MOD_NOREPEAT;
    let mut held_groups = Vec::new();
    for m in mods {
        let flag = modifier_flag(m).ok_or_else(|| format!("'{spec}': '{m}' is not a modifier"))?;
        if modifiers & flag == 0 {
            held_groups.push(modifier_vks(flag));
        }
        modifiers |= flag;
    }
    held_groups.push(vec![vk]);
    Ok(Hotkey { modifiers, vk, held_groups })
}

impl Hotkey {
    /// True while every part of the combo is down according to `is_down`.
    pub fn is_held(&self, is_down: impl Fn(u32) -> bool) -> bool {
        self.held_groups.iter().all(|g| g.iter().any(|&vk| is_down(vk)))
    }

    /// RegisterHotKey swallows the main key, so the focused app sees Alt go
    /// down and up alone and opens its menu bar on release.
    pub fn needs_menu_mask(&self) -> bool {
        self.modifiers & MOD_ALT != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_alt_f() {
        let h = parse("alt+f").unwrap();
        assert_eq!(h.modifiers, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(h.vk, 0x46);
        assert_eq!(h.held_groups, vec![vec![0x12], vec![0x46]]);
    }

    #[test]
    fn parses_multi_modifier_and_function_key() {
        let h = parse("Ctrl + Shift + F9").unwrap();
        assert_eq!(h.modifiers, MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT);
        assert_eq!(h.vk, 0x78);
    }

    #[test]
    fn sided_modifier_is_side_agnostic() {
        let h = parse("right ctrl+\\").unwrap();
        assert_eq!(h.modifiers, MOD_NOREPEAT | MOD_CONTROL);
        assert_eq!(h.held_groups[0], vec![0x11]);
    }

    #[test]
    fn rejects_bare_modifier_unknown_key_and_empty() {
        assert!(parse("right ctrl").is_err());
        assert!(parse("alt+nope").is_err());
        assert!(parse("f+alt").is_err());
        assert!(parse("").is_err());
    }

    #[test]
    fn only_alt_hotkeys_need_a_menu_mask() {
        assert!(parse("alt+f").unwrap().needs_menu_mask());
        assert!(parse("ctrl+alt+f").unwrap().needs_menu_mask());
        assert!(!parse("ctrl+f9").unwrap().needs_menu_mask());
        assert!(!parse("f9").unwrap().needs_menu_mask());
    }

    #[test]
    fn held_needs_every_group() {
        let h = parse("win+f").unwrap();
        assert!(h.is_held(|vk| vk == 0x5C || vk == 0x46));
        assert!(!h.is_held(|vk| vk == 0x46));
    }
}
