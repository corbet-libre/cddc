//! Reading ddcutil's answer for VCP 0x60 (input source).

/// The input number out of `ddcutil getvcp 60 --terse` output.
///
/// A simple non-continuous feature reads `VCP 60 SNC x12`. The answer is looked for on EVERY line:
/// ddcutil 3.x prints diagnostics such as `Nothing to read from /sys/class` on STDOUT ahead of it
/// while its scan meets an invalid display (measured on the Elitebook 2026-11-10 20:17 with the KVM
/// on the laptop; a parser that read line 1 was blind to the laptop's own input, 0x1b).
pub fn parse_input(text: &str) -> Option<u8> {
    for line in text.lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some("VCP") || words.next() != Some("60") || words.next() != Some("SNC")
        {
            continue;
        }
        let Some(value) = words.next() else { continue };
        let Some(hex) = value.strip_prefix('x') else {
            continue;
        };
        if hex.is_empty() || hex.len() > 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(n) = u8::from_str_radix(hex, 16) {
            return Some(n);
        }
    }
    None
}

/// A short human label for the inputs of the Dell U4323QE this estate uses; anything else is
/// described by its number only (the code is the fact, the label is a courtesy).
pub fn input_label(input: u8) -> &'static str {
    match input {
        0x0f => "DisplayPort-1",
        0x11 => "HDMI-1",
        0x12 => "HDMI-2",
        0x1b => "USB-C",
        _ => "other input",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plain_answer() {
        assert_eq!(parse_input("VCP 60 SNC x12\n"), Some(0x12));
        assert_eq!(parse_input("VCP 60 SNC x1b"), Some(0x1b));
        assert_eq!(parse_input("VCP 60 SNC x0F"), Some(0x0f));
    }

    #[test]
    fn the_answer_behind_ddcutils_stdout_diagnostics() {
        // Seen live: four diagnostics, then the answer.
        let text = "Nothing to read from /sys/class\n".repeat(4) + "VCP 60 SNC x1b\n";
        assert_eq!(parse_input(&text), Some(0x1b));
    }

    #[test]
    fn nothing_that_is_not_the_answer_counts() {
        for junk in [
            "",
            "Display 1 is on fire",
            "VCP 60 SNC",
            "VCP 60 SNC x",
            "VCP 60 SNC xzz",
            "VCP 60 SNC x123",
            "VCP 60 SNC 12",
            "VCP 61 SNC x12",
            "VCP 60 C 12 255",
            "Nothing to read from /sys/class\nNothing to read from /sys/class\n",
        ] {
            assert_eq!(parse_input(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn the_first_valid_answer_wins() {
        assert_eq!(parse_input("VCP 60 SNC x12\nVCP 60 SNC x1b\n"), Some(0x12));
    }

    #[test]
    fn labels_are_a_courtesy() {
        assert_eq!(input_label(0x12), "HDMI-2");
        assert_eq!(input_label(0x1b), "USB-C");
        assert_eq!(input_label(0x42), "other input");
    }
}
