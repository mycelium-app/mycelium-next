use std::{cmp::Reverse, collections::BTreeSet};

use memory_protocol::memory::{Memory, MemoryId};

/// Those that have any of the words. The more words match the better, then the
/// rarer those words are, then the newer the memory. `with_words` names the
/// memories that have each word.
///
/// How rare a word is depends on `readable` alone, so the order says nothing
/// about memories that the reader may not see.
pub fn best<'a>(
    with_words: &[BTreeSet<MemoryId>],
    readable: impl Iterator<Item = &'a Memory>,
    limit: usize,
) -> Vec<&'a Memory> {
    let matches = readable.filter_map(|memory| {
        let words = 0..with_words.len();
        let matched = words.filter(|word| with_words[*word].contains(&memory.id));
        let matched: Vec<usize> = matched.collect();
        (!matched.is_empty()).then_some((memory, matched))
    });
    let matches: Vec<_> = matches.collect();
    let mut times_found = vec![0_usize; with_words.len()];
    for word in matches.iter().flat_map(|(_, matched)| matched) {
        times_found[*word] += 1;
    }

    let ranked = matches.into_iter().map(|(memory, matched)| {
        let how_common: usize = matched.iter().map(|word| times_found[*word]).sum();
        let order = (
            Reverse(matched.len()),
            how_common,
            Reverse(memory.learned.at),
            Reverse(memory.id),
        );
        (order, memory)
    });
    let mut ranked: Vec<_> = ranked.collect();
    ranked.sort_by_key(|(order, _)| *order);
    let best = ranked.into_iter().take(limit);
    best.map(|(_, memory)| memory).collect()
}
