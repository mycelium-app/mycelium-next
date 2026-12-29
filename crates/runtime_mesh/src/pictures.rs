//! The pictures two people compare, and how they are picked.
//!
//! The list and the way seven of them are chosen from 42 bits are from
//! Matrix's specification, "SAS method: `emoji`":
//! <https://spec.matrix.org/latest/client-server-api/#sas-method-emoji>. The
//! list is `data-definitions/sas-emoji.json` in
//! <https://github.com/matrix-org/matrix-spec>, under the Apache License 2.0 in
//! `licences/matrix-spec-APACHE-2.0.txt`.

/// One of Matrix's 64 pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Picture {
    /// The place in Matrix's list, from 0. Names the image to show where no
    /// emoji font is installed.
    pub number: u8,
    pub emoji: &'static str,
    pub name: &'static str,
}

pub type Pictures = [Picture; 7];

pub fn pictures(bytes: [u8; 6]) -> Pictures {
    let bits = bytes
        .iter()
        .fold(0_u64, |bits, byte| bits << 8 | u64::from(*byte));

    std::array::from_fn(|place| {
        let number = (bits >> (42 - 6 * place) & 63) as u8;
        let (emoji, name) = ALL[usize::from(number)];

        Picture {
            number,
            emoji,
            name,
        }
    })
}

const ALL: [(&str, &str); 64] = [
    ("\u{1F436}", "Dog"),
    ("\u{1F431}", "Cat"),
    ("\u{1F981}", "Lion"),
    ("\u{1F40E}", "Horse"),
    ("\u{1F984}", "Unicorn"),
    ("\u{1F437}", "Pig"),
    ("\u{1F418}", "Elephant"),
    ("\u{1F430}", "Rabbit"),
    ("\u{1F43C}", "Panda"),
    ("\u{1F413}", "Rooster"),
    ("\u{1F427}", "Penguin"),
    ("\u{1F422}", "Turtle"),
    ("\u{1F41F}", "Fish"),
    ("\u{1F419}", "Octopus"),
    ("\u{1F98B}", "Butterfly"),
    ("\u{1F337}", "Flower"),
    ("\u{1F333}", "Tree"),
    ("\u{1F335}", "Cactus"),
    ("\u{1F344}", "Mushroom"),
    ("\u{1F30F}", "Globe"),
    ("\u{1F319}", "Moon"),
    ("\u{2601}\u{FE0F}", "Cloud"),
    ("\u{1F525}", "Fire"),
    ("\u{1F34C}", "Banana"),
    ("\u{1F34E}", "Apple"),
    ("\u{1F353}", "Strawberry"),
    ("\u{1F33D}", "Corn"),
    ("\u{1F355}", "Pizza"),
    ("\u{1F382}", "Cake"),
    ("\u{2764}\u{FE0F}", "Heart"),
    ("\u{1F600}", "Smiley"),
    ("\u{1F916}", "Robot"),
    ("\u{1F3A9}", "Hat"),
    ("\u{1F453}", "Glasses"),
    ("\u{1F527}", "Spanner"),
    ("\u{1F385}", "Santa"),
    ("\u{1F44D}", "Thumbs Up"),
    ("\u{2602}\u{FE0F}", "Umbrella"),
    ("\u{231B}", "Hourglass"),
    ("\u{23F0}", "Clock"),
    ("\u{1F381}", "Gift"),
    ("\u{1F4A1}", "Light Bulb"),
    ("\u{1F4D5}", "Book"),
    ("\u{270F}\u{FE0F}", "Pencil"),
    ("\u{1F4CE}", "Paperclip"),
    ("\u{2702}\u{FE0F}", "Scissors"),
    ("\u{1F512}", "Lock"),
    ("\u{1F511}", "Key"),
    ("\u{1F528}", "Hammer"),
    ("\u{260E}\u{FE0F}", "Telephone"),
    ("\u{1F3C1}", "Flag"),
    ("\u{1F682}", "Train"),
    ("\u{1F6B2}", "Bicycle"),
    ("\u{2708}\u{FE0F}", "Aeroplane"),
    ("\u{1F680}", "Rocket"),
    ("\u{1F3C6}", "Trophy"),
    ("\u{26BD}", "Ball"),
    ("\u{1F3B8}", "Guitar"),
    ("\u{1F3BA}", "Trumpet"),
    ("\u{1F514}", "Bell"),
    ("\u{2693}", "Anchor"),
    ("\u{1F3A7}", "Headphones"),
    ("\u{1F4C1}", "Folder"),
    ("\u{1F4CC}", "Pin"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(bytes: [u8; 6]) -> [u8; 7] {
        pictures(bytes).map(|picture| picture.number)
    }

    #[test]
    fn matches_the_values_in_matrix_own_library() {
        assert_eq!(numbers([0; 6]), [0; 7]);
        assert_eq!(numbers([0xFF; 6]), [63; 7]);
    }

    #[test]
    fn reads_six_bits_at_a_time_and_ignores_the_last_six() {
        let bits = 0b000001_000010_000011_000100_000101_000110_000111_111111_u64;
        let bytes = bits.to_be_bytes();

        assert_eq!(
            numbers(bytes[2..].try_into().unwrap()),
            [1, 2, 3, 4, 5, 6, 7]
        );
    }

    #[test]
    fn names_the_pictures_as_matrix_does() {
        let first = pictures([0; 6])[0];
        let last = pictures([0xFF; 6])[0];

        assert_eq!((first.emoji, first.name), ("\u{1F436}", "Dog"));
        assert_eq!((last.emoji, last.name), ("\u{1F4CC}", "Pin"));
    }
}
