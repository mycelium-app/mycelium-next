use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use memory_protocol::memory::{Memory, MemoryId, Place};
use rusqlite::{Connection, params};

/// Words that say nothing about what a text is about.
const COMMON: &[&str] = &[
    "a", "about", "after", "all", "an", "and", "any", "are", "as", "at", "be", "been", "before",
    "but", "by", "can", "did", "do", "does", "for", "from", "had", "has", "have", "how", "i", "if",
    "in", "into", "is", "it", "its", "me", "my", "no", "not", "now", "of", "on", "only", "or",
    "our", "out", "over", "so", "some", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "to", "up", "was", "we", "were", "what", "when", "where", "which",
    "who", "why", "will", "with", "you", "your", "should", "would", "could",
];

/// Finds memories by the basic form of their words, so that "tests" finds
/// "test". It lives in memory. Each place is searched by itself, so that the time
/// a search takes says nothing about places that were not asked for.
#[derive(Default)]
pub struct Index {
    places: BTreeMap<Place, Connection>,
    rows: BTreeMap<MemoryId, (Place, i64)>,
}

impl Index {
    pub fn put(&mut self, memory: &Memory) -> rusqlite::Result<()> {
        self.remove(memory.id)?;
        let filed = &memory.filed;
        let database = match self.places.entry(filed.place) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => {
                let database = Connection::open_in_memory()?;
                database.execute_batch(
                    "CREATE VIRTUAL TABLE memories
                     USING fts5(words, id UNINDEXED, tokenize = 'porter unicode61');",
                )?;
                new.insert(database)
            }
        };
        let words = format!("{} {} {}", memory.text, filed.subject, filed.heading);
        database.execute(
            "INSERT INTO memories (words, id) VALUES (?1, ?2)",
            params![words, memory.id.to_string()],
        )?;
        let row = (filed.place, database.last_insert_rowid());
        self.rows.insert(memory.id, row);
        Ok(())
    }

    pub fn remove(&mut self, id: MemoryId) -> rusqlite::Result<()> {
        let row = self.rows.remove(&id);
        if let Some((place, row)) = row
            && let Some(database) = self.places.get(&place)
        {
            database.execute("DELETE FROM memories WHERE rowid = ?1", [row])?;
        }

        Ok(())
    }

    /// For each word of the query, the memories of these places that have it.
    pub fn with_words(
        &self,
        query: &str,
        places: &BTreeSet<Place>,
    ) -> rusqlite::Result<Vec<BTreeSet<MemoryId>>> {
        let query = query.to_lowercase();
        let words = query.split(|character: char| !character.is_alphanumeric());
        let words: BTreeSet<&str> = words
            .filter(|word| !word.is_empty() && !COMMON.contains(word))
            .collect();
        let mut found = vec![BTreeSet::new(); words.len()];
        for database in places.iter().filter_map(|place| self.places.get(place)) {
            let mut search =
                database.prepare_cached("SELECT id FROM memories WHERE memories MATCH ?1")?;
            for (word, found) in words.iter().zip(&mut found) {
                let ids =
                    search.query_map([format!("\"{word}\"")], |row| row.get::<_, String>(0))?;
                for id in ids {
                    found.extend(id?.parse::<MemoryId>());
                }
            }
        }

        Ok(found)
    }
}
