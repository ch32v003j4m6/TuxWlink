//! Translation of the wlink library's log lines. wlink writes English text
//! with values in it ("Flash size 16KiB"); each line is matched against the
//! templates below, whose `{}` places take any text, and given in the
//! current language with the same values. Lines without a template stay
//! as they are (register dumps, raw USB data).

use crate::i18n::{Lang, lang, t_in, tf_in};

/// The texts wlink logs, as it formats them, `{}` for the values. The first
/// matching template wins, so a longer one goes before a shorter one it
/// starts like.
pub const TEMPLATES: &[&str] = &[
    "Connected to {}",
    "Switch mode for WCH-LinkRV",
    "Cannot switch mode for WCH-LinkRV: not supported",
    "Switch mode WCH-LinkDAP {}",
    "Enable 3.3V Output",
    "Disable 3.3V Output",
    "Enable 5V Output",
    "Disable 5V Output",
    "read data ep {} bytes",
    "Read {} as {} format",
    "ELF target architecture: {}",
    "ELF file carries no RISC-V arch attribute",
    "Failed to read ELF attributes: {}",
    "Merge firmware sections with gap: {}",
    "found {} sections",
    "The debug interface has been opened, there is a risk of code leakage.",
    "Please ensure that the debug interface has been closed before leaving factory!",
    "Failed to open USB device: {}",
    "It's likely the udev rules are not installed properly. Please refer to README.md for more details.",
    "dmi_read: busy, retrying",
    "Not halt, try send",
    "Resume fails",
    "Already running, nop",
    "Resumed",
    "Current WCH-Link variant doesn't support the choosen MCU, please use WCH-LinkE!",
    "CH32V205 requires WCH-Link firmware v3.6 or later, current is v{}. The chip may be misdetected as CH32V20X. Please update the probe firmware.",
    "CH32V205 requires WCH-Link firmware v3.6 or later, current is v{}. Detection and flashing may misbehave. Please update the probe firmware.",
    "Attached chip type ({}) does not match expected chip type ({})",
    "Attached chip: {}",
    "Detach also failed: {}",
    "Chip ESIG: {}",
    "Flash protected: {}",
    "Read protected: {}",
    "Flash is protected, debug access is not available",
    "Flash is write protected!",
    "try to unprotect...",
    "Flash already protected",
    "Flash is protected, unprotecting...",
    "Flash is write protected, unprotecting...",
    "Unknown flash write protect status: {}",
    "Unknown flash protect status: {}",
    "A9 BD F9 F3 sequence detected!",
    "If the chip is just put into debug mode, you should flash the new firmware to the chip first",
    "Or else this indicates a reading to invalid location",
    "Chip UID: {}",
    "RISC-V ISA: {}",
    "RISC-V arch: {}",
    "Flash size {}KiB",
    "Reset failed",
    "Reset status clear failed",
    "Reset status cleared",
    "Reseted",
    "Reattach chip",
    "ESIG flash size is unprogrammed, using the {} family flash size",
    "SRAM CODE split mode: {}",
    "Using write pack size {} data pack size {}",
    "Flash OP written",
    "Fastprogram done",
    "Serial number: {}",
    "error {}, retrying...",
];

/// The line in the current language, or `None` when no template matches.
pub fn translate(message: &str) -> Option<String> {
    translate_in(lang(), message)
}

fn translate_in(lang: Lang, message: &str) -> Option<String> {
    let t = |en| t_in(lang, en);
    // wlink retries the attach a few times; its raw line is cryptic.
    if message.starts_with("error Protocol(85,") && message.ends_with("retrying...") {
        return Some(t("No answer from the chip, retrying…").into());
    }
    TEMPLATES.iter().find_map(|&template| {
        let values = captures(template, message)?;
        // "Flash protected: true" → "… yes".
        let values: Vec<&str> = values
            .into_iter()
            .map(|v| match v {
                "true" => t("yes"),
                "false" => t("no"),
                v => v,
            })
            .collect();
        let args: Vec<&dyn std::fmt::Display> =
            values.iter().map(|v| v as &dyn std::fmt::Display).collect();
        Some(tf_in(lang, template, &args))
    })
}

/// The texts in the `{}` places of `template` if `message` has its form.
fn captures<'a>(template: &str, message: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = template.split("{}");
    let first = parts.next().unwrap_or_default();
    let mut rest = message.strip_prefix(first)?;
    let parts: Vec<&str> = parts.collect();
    let mut values = Vec::with_capacity(parts.len());
    for (i, part) in parts.iter().enumerate() {
        let end = if i + 1 == parts.len() {
            // The last literal ends the message.
            rest.strip_suffix(part).map(str::len)?
        } else {
            rest.find(part)?
        };
        values.push(&rest[..end]);
        rest = &rest[end + part.len()..];
    }
    rest.is_empty().then_some(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_capture_their_values() {
        assert_eq!(captures("Reset failed", "Reset failed"), Some(vec![]));
        assert_eq!(captures("Reset failed", "Reset failed again"), None);
        assert_eq!(
            captures("Flash size {}KiB", "Flash size 16KiB"),
            Some(vec!["16"])
        );
        assert_eq!(
            captures(
                "Read {} as {} format",
                "Read /tmp/a b.hex as IntelHex format"
            ),
            Some(vec!["/tmp/a b.hex", "IntelHex"])
        );
        assert_eq!(
            captures(
                "CH32V205 requires WCH-Link firmware v3.6 or later, current is v{}. The chip may be misdetected as CH32V20X. Please update the probe firmware.",
                "CH32V205 requires WCH-Link firmware v3.6 or later, current is v3.0. The chip may be misdetected as CH32V20X. Please update the probe firmware."
            ),
            Some(vec!["3.0"])
        );
        assert_eq!(captures("Chip UID: {}", "Flash size 16KiB"), None);
    }

    #[test]
    fn lines_are_translated() {
        assert_eq!(
            translate_in(Lang::Ru, "Flash protected: false").as_deref(),
            Some("Флеш-память защищена: нет")
        );
        assert_eq!(
            translate_in(
                Lang::Ru,
                "Connected to WCH-Link v3.0(v36) (WCH-LinkE-CH32V305)"
            )
            .as_deref(),
            Some("Подключено к WCH-Link v3.0(v36) (WCH-LinkE-CH32V305)")
        );
        assert_eq!(translate_in(Lang::Ru, "dmstatus: 0x00400382"), None);
        assert_eq!(
            translate_in(Lang::En, "Flash size 16KiB").as_deref(),
            Some("Flash size 16KiB")
        );
    }
}
