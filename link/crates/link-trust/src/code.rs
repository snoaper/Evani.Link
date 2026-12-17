//! Pairing codes such as `4-amber-kite` (SPEC 2.2 step 1): a number from 1 to
//! 99 and two words from this module's own list of 256 everyday words.
//!
//! That is 99 × 256 × 256, about 6.5 million codes (22.6 bits): far too few to
//! use as a key on its own. The code is only ever fed into the SPAKE2 exchange
//! in [`crate::pairing`], where someone without it gets exactly one guess, and
//! the computer showing the code accepts one attempt and then lets it lapse.
//! The code itself is never sent.

use std::fmt;

/// Our own word list: short, common, easy to say and type, no two alike.
/// Exactly 256, so one random byte picks one word with no bias.
pub const WORDS: [&str; 256] = [
    "acorn", "amber", "anchor", "apple", "arrow", "aspen", "badge", "bagel", "bamboo", "banjo",
    "basil", "beach", "beaver", "berry", "birch", "bison", "blossom", "boat", "bonfire", "bread",
    "brick", "bridge", "brook", "broom", "bucket", "buffalo", "button", "cabin", "cable", "cactus",
    "camel", "candle", "canoe", "canyon", "carpet", "carrot", "castle", "cedar", "cello", "chalk",
    "cherry", "chess", "cider", "cinema", "circus", "clay", "cliff", "clock", "cloud", "clover",
    "coast", "cobalt", "cocoa", "comet", "compass", "copper", "coral", "cotton", "cowboy", "crane",
    "crayon", "creek", "crystal", "cube", "daisy", "delta", "desert", "diamond", "dolphin",
    "donkey", "dragon", "drum", "dune", "eagle", "easel", "ember", "falcon", "feather", "fern",
    "ferry", "fig", "flame", "flute", "forest", "fossil", "fox", "frost", "garden", "garlic",
    "gecko", "ginger", "glacier", "globe", "goose", "granite", "grape", "gravel", "guitar",
    "hammer", "harbor", "harvest", "hazel", "hedge", "heron", "hill", "honey", "hornet", "igloo",
    "iris", "island", "ivory", "jacket", "jade", "jaguar", "jasmine", "jelly", "jigsaw", "jungle",
    "kayak", "kettle", "kitten", "kite", "koala", "ladder", "lagoon", "lake", "lantern", "laptop",
    "lava", "lemon", "lily", "lion", "llama", "lobster", "locket", "lotus", "magnet", "mango",
    "maple", "marble", "meadow", "melon", "meteor", "mint", "mirror", "mitten", "monkey", "moon",
    "moose", "moss", "muffin", "mule", "needle", "nest", "nickel", "noodle", "nutmeg", "oasis",
    "ocean", "olive", "onion", "orbit", "orchid", "otter", "owl", "oyster", "paddle", "panda",
    "paper", "parrot", "peach", "peanut", "pearl", "pebble", "pelican", "pencil", "pepper",
    "piano", "pigeon", "pillow", "pine", "planet", "plum", "pocket", "pond", "poppy", "puffin",
    "pumpkin", "quartz", "rabbit", "radar", "radish", "rain", "raven", "reef", "ribbon", "river",
    "robin", "rocket", "rose", "ruby", "saddle", "sage", "salmon", "sand", "scarf", "shell",
    "shore", "silver", "sled", "slate", "snow", "sofa", "spark", "spider", "spoon", "spruce",
    "squid", "star", "stone", "storm", "straw", "sugar", "summit", "sun", "swan", "table",
    "teapot", "tiger", "timber", "toast", "topaz", "torch", "tower", "trail", "trout", "tulip",
    "tuna", "turtle", "valley", "violet", "walnut", "walrus", "wave", "whale", "wheat", "willow",
    "window", "winter", "wizard", "wolf", "wool", "yacht", "yarn", "zebra", "zinc",
];

/// Highest number in a code.
const MAX_NUMBER: u8 = 99;

/// A pairing code. Shown as `4-amber-kite`; [`fmt::Debug`] hides it so it does
/// not end up in logs by accident.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PairCode {
    number: u8,
    words: [u8; 2],
}

impl PairCode {
    /// A fresh random code from the operating system's secure random source.
    pub fn generate() -> anyhow::Result<Self> {
        let mut b = [0u8; 1];
        // 198 = 2 × 99: rejecting higher bytes keeps every number equally likely.
        let number = loop {
            getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("no secure random source: {e}"))?;
            if b[0] < 2 * MAX_NUMBER {
                break b[0] % MAX_NUMBER + 1;
            }
        };
        let mut words = [0u8; 2];
        getrandom::fill(&mut words).map_err(|e| anyhow::anyhow!("no secure random source: {e}"))?;
        Ok(Self { number, words })
    }

    /// The code's public part, the number (1 to 99). Advertised on the local
    /// network while pairing so the joiner can find the right computer; the two
    /// words stay secret and only feed SPAKE2 (BUILD-PLAN 8.1 note 1).
    pub fn number(&self) -> u8 {
        self.number
    }

    /// Reads a code as a person typed it: any case, with dashes, spaces, dots
    /// or underscores between the parts. Errors are plain sentences.
    pub fn parse(text: &str) -> Result<Self, String> {
        let lower = text.trim().to_lowercase();
        let parts: Vec<&str> = lower
            .split(|c: char| c == '-' || c == '_' || c == '.' || c.is_whitespace())
            .filter(|p| !p.is_empty())
            .collect();
        let [number, w1, w2] = parts.as_slice() else {
            return Err(
                "A pairing code is a number and two words, like 4-amber-kite. Check the code on \
                 the other computer's screen."
                    .into(),
            );
        };
        let number = number
            .parse::<u8>()
            .ok()
            .filter(|n| (1..=MAX_NUMBER).contains(n))
            .ok_or_else(|| {
                format!(
                    "A pairing code starts with a number from 1 to {MAX_NUMBER}, like \
                     4-amber-kite; \"{number}\" is not one."
                )
            })?;
        let word = |w: &str| -> Result<u8, String> {
            WORDS
                .iter()
                .position(|x| *x == w)
                .map(|i| i as u8)
                .ok_or_else(|| {
                    format!(
                        "\"{w}\" is not one of the pairing code words. Check the spelling on \
                         the other computer's screen."
                    )
                })
        };
        Ok(Self {
            number,
            words: [word(w1)?, word(w2)?],
        })
    }

    /// The bytes fed to SPAKE2: always the tidy form, so `4 Amber KITE` and
    /// `4-amber-kite` are the same code.
    pub fn secret_bytes(&self) -> Vec<u8> {
        self.to_string().into_bytes()
    }

    /// The same number with different words: a code that is surely wrong.
    /// For tests.
    pub fn a_different_code(&self) -> Self {
        Self {
            number: if self.number == MAX_NUMBER {
                1
            } else {
                self.number + 1
            },
            words: self.words,
        }
    }
}

impl fmt::Display for PairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}-{}-{}",
            self.number, WORDS[self.words[0] as usize], WORDS[self.words[1] as usize]
        )
    }
}

impl fmt::Debug for PairCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairCode(hidden)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_list_is_256_distinct_simple_words() {
        let mut seen = std::collections::HashSet::new();
        for w in WORDS {
            assert!(seen.insert(w), "{w} is in the list twice");
            assert!((3..=7).contains(&w.len()), "{w}: 3 to 7 letters");
            assert!(
                w.bytes().all(|b| b.is_ascii_lowercase()),
                "{w}: plain lowercase letters"
            );
        }
        assert_eq!(seen.len(), 256);
    }

    #[test]
    fn generated_codes_read_back_and_vary() {
        let mut distinct = std::collections::HashSet::new();
        for _ in 0..200 {
            let c = PairCode::generate().unwrap();
            let shown = c.to_string();
            assert_eq!(PairCode::parse(&shown).unwrap(), c, "{shown}");
            assert!((1..=99).contains(&c.number));
            distinct.insert(shown);
        }
        assert!(distinct.len() > 190, "codes should almost never repeat");
        assert_eq!(
            format!("{:?}", PairCode::generate().unwrap()),
            "PairCode(hidden)"
        );
    }

    #[test]
    fn typing_is_forgiving_but_typos_are_caught() {
        let c = PairCode::parse("4-amber-kite").unwrap();
        assert_eq!(c.to_string(), "4-amber-kite");
        for typed in [
            "  4 Amber KITE ",
            "4_amber_kite",
            "4.amber.kite",
            "04-amber-kite",
        ] {
            assert_eq!(PairCode::parse(typed).unwrap(), c, "{typed:?}");
        }
        assert_eq!(c.secret_bytes(), b"4-amber-kite");
        assert!(
            PairCode::parse("4-ambr-kite")
                .unwrap_err()
                .contains("\"ambr\" is not one")
        );
        assert!(
            PairCode::parse("0-amber-kite")
                .unwrap_err()
                .contains("from 1 to 99")
        );
        assert!(
            PairCode::parse("100-amber-kite")
                .unwrap_err()
                .contains("from 1 to 99")
        );
        assert!(
            PairCode::parse("amber-kite")
                .unwrap_err()
                .contains("a number and two words")
        );
        assert!(
            PairCode::parse("")
                .unwrap_err()
                .contains("a number and two words")
        );
        assert_ne!(c.a_different_code(), c);
    }
}
