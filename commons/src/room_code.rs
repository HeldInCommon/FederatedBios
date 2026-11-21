//! Room codes made of two words (decision record 0031), such as `MOON-SALT`:
//! easy to read off a projector, say aloud and type. The words are in
//! `commons/room-words.txt`; the desktop app picks two at random when it
//! opens a local commons to the room, and this module reads them back.
//!
//! A code is compared with its spaces and dashes taken out
//! (`vouching::tidy_room_code`), so `moon salt`, `Moon-Salt` and `MOONSALT`
//! all match. Older six-letter codes (`KTRMWX`, decision record 0027) are
//! still understood, so a join link from an older app keeps working.
//!
//! Everything here is pure.

/// The word list, compiled into the binary. `include_str!` reads the file
/// when the code is *compiled*, so the list can't change while it runs.
const WORD_FILE: &str = include_str!("../room-words.txt");

/// Every word in the list, in capitals, skipping comments and blank lines.
fn words() -> impl Iterator<Item = &'static str> {
    WORD_FILE.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'))
}

/// How many words the list holds (for tests and the decision record's sums).
pub fn word_count() -> usize {
    words().count()
}

/// Is `w` (any case) one of the words?
fn is_word(w: &str) -> bool {
    words().any(|word| word.eq_ignore_ascii_case(w))
}

/// `tidied` (capitals, no spaces or dashes) read as two words from the list,
/// if it can be: `MOONSALT` gives `("MOON", "SALT")`. When it can be split
/// more than one way (`SEATEAR`), the first split from the left wins; the
/// code is still compared whole, so which one doesn't matter.
pub fn two_words(tidied: &str) -> Option<(String, String)> {
    // Every split point that leaves at least one letter on each side.
    // `char_indices` gives byte positions, so this is safe even if someone
    // types a letter outside ASCII.
    tidied.char_indices().skip(1).find_map(|(at, _)| {
        let (first, second) = tidied.split_at(at);
        (is_word(first) && is_word(second)).then(|| (first.to_uppercase(), second.to_uppercase()))
    })
}

/// How to show a tidied code to people: two words joined by a dash
/// (`MOON-SALT`), or an older six-letter code in threes (`KTR MWX`).
pub fn display(tidied: &str) -> String {
    match two_words(tidied) {
        Some((first, second)) => format!("{first}-{second}"),
        None => {
            let letters: Vec<char> = tidied.chars().collect();
            letters.chunks(3).map(|chunk| chunk.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
        }
    }
}

/// How a tidied code goes in a join link: `MOON-SALT` for two words (easy
/// to read in the address bar), or as it is for an older code. Never has a
/// space, so it's safe in a path.
pub fn for_link(tidied: &str) -> String {
    match two_words(tidied) {
        Some((first, second)) => format!("{first}-{second}"),
        None => tidied.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_long_enough_and_every_word_is_short_and_plain() {
        // Two words from 1,000 give a million codes: with the room's limit of
        // 200 wrong guesses, a guesser's chance is about 1 in 5,000.
        assert!(word_count() >= 1000, "{}", word_count());
        for w in words() {
            assert!((3..=5).contains(&w.len()) && w.chars().all(|c| c.is_ascii_lowercase()), "{w:?}");
        }
        let mut sorted: Vec<&str> = words().collect();
        sorted.dedup();
        assert_eq!(sorted.len(), word_count(), "no word twice");
    }

    #[test]
    fn a_code_splits_into_its_two_words() {
        assert_eq!(two_words("MOONSALT"), Some(("MOON".into(), "SALT".into())));
        assert_eq!(two_words("moonsalt"), Some(("MOON".into(), "SALT".into())));
        assert_eq!(two_words("MOON"), None, "one word isn't a code");
        assert_eq!(two_words("MOONSALTPEAR"), None, "nor are three");
        assert_eq!(two_words("KTRMWX"), None);
        assert_eq!(two_words(""), None);
        assert_eq!(two_words("ÉTÉSALT"), None, "letters outside ASCII don't panic");
    }

    #[test]
    fn codes_are_shown_as_words_or_in_threes() {
        assert_eq!(display("MOONSALT"), "MOON-SALT");
        assert_eq!(display("KTRMWX"), "KTR MWX");
        assert_eq!(for_link("MOONSALT"), "MOON-SALT");
        assert_eq!(for_link("KTRMWX"), "KTRMWX");
    }
}
