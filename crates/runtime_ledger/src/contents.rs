//! This node's copy of the ledger in memory. A change only opens the rows it
//! wrote, so what it costs does not depend on how much apps store.

use std::{collections::HashMap, sync::Arc};

use tokio::sync::mpsc::{UnboundedReceiver, error::TryRecvError};

use crate::{
    facts::{Edit, Fact, FactError, Facts, Name},
    key::LedgerKey,
    ledger::LedgerError,
    records::Records,
    voter::{Applied, LogId, Row, RowId, Store, VoterError, Write},
};

#[derive(Clone, Default)]
pub(crate) struct Contents {
    pub facts: Arc<Facts>,
    pub records: Records,
    /// The last place in the ledger that may have changed more than records.
    pub facts_changed: u64,
}

pub(crate) type Names = HashMap<RowId, Name>;

pub(crate) struct Reader {
    pub at: LogId,
    pub contents: Arc<Contents>,
    names: Names,
    news: UnboundedReceiver<Applied>,
}

impl Contents {
    /// Rows of a kind this version does not know have no name, and stay in the
    /// ledger.
    pub fn open(at: u64, rows: &[Row], key: &LedgerKey) -> Result<(Self, Names), FactError> {
        let mut contents = Self::default();
        let mut names = Names::with_capacity(rows.len());
        for row in rows {
            let value = key.open(&row.id, &row.value)?;
            if let Ok(fact) = serde_json::from_slice::<Fact>(&value) {
                names.insert(row.id, fact.name());
                contents.apply(Edit::Put(fact), at);
            }
        }

        Arc::make_mut(&mut contents.facts).at = at;
        contents.facts_changed = at;
        contents.records.opened(at);
        Ok((contents, names))
    }

    fn apply(&mut self, edit: Edit, at: u64) {
        match edit {
            Edit::Put(Fact::Stored(stored)) => self.records.put(stored),
            Edit::Remove(Name::Stored(name)) => self.records.remove(name, at),
            edit => {
                Arc::make_mut(&mut self.facts).apply(&edit);
                self.facts_changed = at;
            }
        }
    }

    fn arrived(
        &mut self,
        at: u64,
        writes: &[Write],
        names: &mut Names,
        key: &LedgerKey,
    ) -> Result<(), FactError> {
        Arc::make_mut(&mut self.facts).at = at;
        if writes.is_empty() {
            self.facts_changed = at;
        }

        for write in writes {
            let before = names.remove(&write.id);
            let fact = match &write.value {
                Some(sealed) => serde_json::from_slice::<Fact>(&key.open(&write.id, sealed)?).ok(),
                None => None,
            };
            if let Some(fact) = fact {
                names.insert(write.id, fact.name());
                self.apply(Edit::Put(fact), at);
            } else if let Some(before) = before {
                self.apply(Edit::Remove(before), at);
            }
        }

        Ok(())
    }
}

impl Reader {
    /// `None` while the ledger is empty.
    pub fn open(store: &Store, key: &LedgerKey) -> Result<Option<Self>, LedgerError> {
        let (at, rows, news) = store.follow().map_err(VoterError::from)?;
        let Some(at) = at else {
            return Ok(None);
        };
        let (contents, names) = Contents::open(at.index, &rows, key)?;
        Ok(Some(Self {
            at,
            contents: Arc::new(contents),
            names,
            news,
        }))
    }

    /// Returns `None` if every row may have been replaced, and it has to be
    /// opened again.
    pub fn caught_up(mut self, key: &LedgerKey) -> Result<Option<Self>, LedgerError> {
        loop {
            match self.news.try_recv() {
                Ok(applied) if applied.at <= self.at => {}
                Ok(applied) => {
                    let contents = Arc::make_mut(&mut self.contents);
                    contents.arrived(applied.at.index, &applied.writes, &mut self.names, key)?;
                    self.at = applied.at;
                }
                Err(TryRecvError::Empty) => return Ok(Some(self)),
                Err(TryRecvError::Disconnected) => return Ok(None),
            }
        }
    }
}
