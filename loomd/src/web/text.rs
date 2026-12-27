//! How much room a text takes, estimated, since only the browser can measure it.

/// The width of each printable ASCII character in Noto Sans, in thousandths of the font size. It
/// is among the wider of the fonts `system-ui` stands for.
const WIDTHS: [u16; 95] = [
    260, 269, 408, 646, 572, 831, 732, 225, 300, 300, 551, 572, 268, 322, 268, 372, 572, 572, 572,
    572, 572, 572, 572, 572, 572, 572, 268, 268, 572, 572, 572, 434, 899, 639, 650, 632, 730, 556,
    519, 728, 741, 339, 273, 619, 524, 907, 760, 781, 605, 781, 622, 549, 556, 731, 600, 930, 586,
    566, 572, 329, 372, 329, 572, 444, 281, 561, 615, 480, 615, 564, 344, 615, 618, 258, 258, 534,
    258, 935, 618, 605, 615, 615, 413, 479, 361, 618, 508, 786, 529, 510, 470, 380, 551, 380, 572,
];

/// Added to every width, so that a font a little wider still fits.
const MARGIN: f64 = 1.02;

/// The width of `text` on one line, in pixels, at a font size of `size` pixels.
pub(super) fn width(text: &str, size: f64) -> f64 {
    text.chars().map(|c| advance(c, size)).sum()
}

/// How many lines `text` takes in `room` pixels, broken between words, and within a word that is
/// longer than a line.
pub(super) fn lines(text: &str, size: f64, room: f64) -> usize {
    let space = advance(' ', size);
    let (mut lines, mut used) = (1, 0.0);
    for word in text.split_whitespace() {
        let whole = width(word, size);
        if used > 0.0 && used + space + whole <= room {
            used += space + whole;
            continue;
        }
        if used > 0.0 {
            lines += 1;
            used = 0.0;
        }
        for c in word.chars() {
            let next = advance(c, size);
            if used > 0.0 && used + next > room {
                lines += 1;
                used = 0.0;
            }
            used += next;
        }
    }
    lines
}

fn advance(c: char, size: f64) -> f64 {
    let thousandths = match c {
        ' '..='~' => WIDTHS[c as usize - ' ' as usize],
        // Accented Latin letters, Greek and Cyrillic.
        '\u{a0}'..='\u{52f}' => 780,
        // Chinese, Japanese and Korean, emoji, and whatever else could be wide.
        _ => 1250,
    };
    f64::from(thousandths) / 1000.0 * size * MARGIN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_breaks_between_words_and_within_a_long_one() {
        for (text, expected) in [
            ("", 1),
            ("short", 1),
            ("two words that need more than one line", 4),
            ("Donaudampfschifffahrtsgesellschaftskapitän", 4),
            ("a Donaudampfschifffahrtsgesellschaftskapitän", 5),
            ("漢字漢字漢字漢字", 2),
        ] {
            assert_eq!(lines(text, 15.0, 100.0), expected, "{text}");
        }
    }
}
