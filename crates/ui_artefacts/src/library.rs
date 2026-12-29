//! The artefacts and pages that the person can open.

use std::collections::HashSet;

use artefacts_client::{Artefact, Author, Collection, Content, Kind, Page, Place, Target};
use jiff::Timestamp;
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Library {
    pub artefacts: Vec<Artefact>,
    pub pages: Vec<Page>,
    pub collections: Vec<Collection>,
}

/// An artefact or a page, as a list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub target: Target,
    pub kind: Kind,
    pub title: String,
    pub is_starred: bool,
    pub edited_at: Timestamp,
    pub edited_by: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    /// What a person made, and no agent.
    Yours,
    Public,
}

/// A line of the tree of pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Branch<'a> {
    pub of: BranchOf<'a>,
    pub depth: usize,
    /// `None` without pages below it.
    pub is_open: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchOf<'a> {
    Collection(&'a Collection),
    Page(&'a Page),
}

impl Library {
    pub fn entry(&self, target: Target) -> Option<Entry> {
        match target {
            Target::Artefact(id) => self.artefact(id).map(of_artefact),
            Target::Page(id) => self.page(id).map(of_page),
        }
    }

    /// `None` if it is gone, or can only be seen in the service itself.
    pub fn content(&self, target: Target) -> Option<Content> {
        match target {
            Target::Artefact(id) => self.artefact(id)?.content(),
            Target::Page(id) => self.page(id).map(|page| Content::Page(page.id)),
        }
    }

    /// Where it is kept.
    pub fn collection_of(&self, target: Target) -> Option<&Collection> {
        let collection = match target {
            Target::Artefact(id) => self.artefact(id)?.collection_id?,
            Target::Page(id) => self.page(id)?.collection_id,
        };
        self.collections.iter().find(|known| known.id == collection)
    }

    /// The collections that a person can put things in.
    pub fn own_collections(&self) -> impl Iterator<Item = &Collection> {
        let collections = self.collections.iter();
        collections.filter(|collection| collection.builtin.is_none())
    }

    /// What the agent of a chat made, the newest first.
    pub fn made_in(&self, chat: &str) -> Vec<Entry> {
        let artefacts = self.artefacts.iter();
        let made = artefacts.filter(|artefact| artefact.chat_id.as_deref() == Some(chat));
        newest_first(made.map(of_artefact))
    }

    /// What a group of the service can open, the newest first.
    pub fn of_group(&self, group: Uuid) -> Vec<Entry> {
        let artefacts = self.artefacts.iter();
        let artefacts = artefacts.filter(|artefact| artefact.group_ids.contains(&group));
        let collections = self.collections.iter();
        let collections: HashSet<Uuid> = collections
            .filter(|collection| collection.group_ids.contains(&group))
            .map(|collection| collection.id)
            .collect();
        let pages = self.pages.iter();
        let pages = pages.filter(|page| collections.contains(&page.collection_id));
        newest_first(artefacts.map(of_artefact).chain(pages.map(of_page)))
    }

    pub fn filtered(&self, filter: Filter) -> Vec<Entry> {
        let artefacts = self.artefacts.iter().filter(|artefact| match filter {
            Filter::All => true,
            Filter::Yours => artefact.created_by_kind == Author::Person,
            Filter::Public => artefact.is_public,
        });
        let pages = self.pages.iter();
        let pages = pages.filter(|page| filter == Filter::Public && page.is_public);
        newest_first(artefacts.map(of_artefact).chain(pages.map(of_page)))
    }

    /// The artefacts and pages with these words in their title.
    pub fn titled(&self, words: &str) -> Vec<Entry> {
        let words = words.to_lowercase();
        let artefacts = self.artefacts.iter().map(of_artefact);
        let all = artefacts.chain(self.pages.iter().map(of_page));
        newest_first(all.filter(|entry| {
            let title = entry.title.to_lowercase();
            words.split_whitespace().all(|word| title.contains(word))
        }))
    }

    /// The collections with pages, and the pages below each that is open.
    pub fn tree(&self, open: &HashSet<Uuid>) -> Vec<Branch<'_>> {
        let mut collections: Vec<&Collection> = self.collections.iter().collect();
        collections.sort_by_key(|collection| collection.position);
        let mut branches = Vec::new();
        for collection in collections {
            let has_pages = self
                .pages
                .iter()
                .any(|page| page.collection_id == collection.id);
            let is_open = open.contains(&collection.id);
            branches.push(Branch {
                of: BranchOf::Collection(collection),
                depth: 0,
                is_open: has_pages.then_some(is_open),
            });
            if is_open {
                self.grow(collection.id, None, 1, open, &mut branches);
            }
        }

        branches
    }

    fn grow<'a>(
        &'a self,
        collection: Uuid,
        parent: Option<Uuid>,
        depth: usize,
        open: &HashSet<Uuid>,
        branches: &mut Vec<Branch<'a>>,
    ) {
        let mut pages: Vec<&Page> = self
            .pages
            .iter()
            .filter(|page| page.collection_id == collection && page.parent_id == parent)
            .collect();
        pages.sort_by_key(|page| page.position);
        for page in pages {
            let mut below = self.pages.iter();
            let has_pages = below.any(|below| below.parent_id == Some(page.id));
            let is_open = open.contains(&page.id);
            branches.push(Branch {
                of: BranchOf::Page(page),
                depth,
                is_open: has_pages.then_some(is_open),
            });
            if has_pages && is_open {
                self.grow(collection, Some(page.id), depth + 1, open, branches);
            }
        }
    }

    /// What a tool worked on, if its answer names exactly one that is known.
    pub fn named_in(&self, text: &str) -> Option<Target> {
        let mut found = ids_in(text).filter_map(|id| {
            let is_page = self.page(id).is_some();
            let is_artefact = self.artefact(id).is_some();
            match (is_page, is_artefact) {
                (true, _) => Some(Target::Page(id)),
                (_, true) => Some(Target::Artefact(id)),
                _ => None,
            }
        });
        let first = found.next()?;
        found.all(|other| other == first).then_some(first)
    }

    pub fn star(&mut self, target: Target, is_starred: bool) {
        match target {
            Target::Artefact(id) => {
                let mut artefacts = self.artefacts.iter_mut();
                if let Some(artefact) = artefacts.find(|artefact| artefact.id == id) {
                    artefact.is_starred = is_starred;
                }
            }
            Target::Page(id) => {
                if let Some(page) = self.pages.iter_mut().find(|page| page.id == id) {
                    page.is_starred = is_starred;
                }
            }
        }
    }

    pub fn rename(&mut self, target: Target, title: &str) {
        match target {
            Target::Artefact(id) => {
                let mut artefacts = self.artefacts.iter_mut();
                if let Some(artefact) = artefacts.find(|artefact| artefact.id == id) {
                    title.clone_into(&mut artefact.title);
                }
            }
            Target::Page(id) => {
                if let Some(page) = self.pages.iter_mut().find(|page| page.id == id) {
                    title.clone_into(&mut page.title);
                }
            }
        }
    }

    /// Puts a page last in its new place, with the pages inside it.
    pub fn move_page(&mut self, id: Uuid, place: Place) {
        let inside = self.inside(id);
        for page in &mut self.pages {
            if page.id == id {
                page.collection_id = place.collection_id;
                page.parent_id = place.parent_id;
                page.position = u32::MAX;
            } else if inside.contains(&page.id) {
                page.collection_id = place.collection_id;
            }
        }
    }

    pub fn move_artefact(&mut self, id: Uuid, collection: Option<Uuid>) {
        let mut artefacts = self.artefacts.iter_mut();
        if let Some(artefact) = artefacts.find(|artefact| artefact.id == id) {
            artefact.collection_id = collection;
        }
    }

    /// A page goes with the pages inside it.
    pub fn remove(&mut self, target: Target) {
        match target {
            Target::Artefact(id) => self.artefacts.retain(|artefact| artefact.id != id),
            Target::Page(id) => {
                let inside = self.inside(id);
                self.pages
                    .retain(|page| page.id != id && !inside.contains(&page.id));
            }
        }
    }

    /// Only an artefact, or a page with the pages inside it.
    pub fn part(&self, target: Target) -> Self {
        match target {
            Target::Artefact(id) => Self {
                artefacts: self.artefact(id).cloned().into_iter().collect(),
                ..Self::default()
            },
            Target::Page(id) => {
                let inside = self.inside(id);
                let pages = self.pages.iter();
                let pages = pages.filter(|page| page.id == id || inside.contains(&page.id));
                Self {
                    pages: pages.cloned().collect(),
                    ..Self::default()
                }
            }
        }
    }

    /// Makes the artefacts and pages of a part as they were in it.
    pub fn put_back(&mut self, part: Self) {
        for artefact in part.artefacts {
            self.artefacts.retain(|known| known.id != artefact.id);
            self.artefacts.push(artefact);
        }

        for page in part.pages {
            self.pages.retain(|known| known.id != page.id);
            self.pages.push(page);
        }
    }

    /// The pages inside a page, at every depth.
    pub fn inside(&self, id: Uuid) -> HashSet<Uuid> {
        let mut inside = HashSet::new();
        let mut parents = vec![id];
        while let Some(parent) = parents.pop() {
            let pages = self.pages.iter();
            for page in pages.filter(|page| page.parent_id == Some(parent)) {
                if inside.insert(page.id) {
                    parents.push(page.id);
                }
            }
        }

        inside
    }

    /// The pages of a collection that a page can be put in, each after the one that it
    /// is inside, with how deep it is. A page cannot go inside itself.
    pub fn parents_in(&self, collection: Uuid, moved: Option<Uuid>) -> Vec<(usize, &Page)> {
        let open: HashSet<Uuid> = self.pages.iter().map(|page| page.id).collect();
        let mut branches = Vec::new();
        self.grow(collection, None, 0, &open, &mut branches);
        let mut barred = moved.map(|id| self.inside(id)).unwrap_or_default();
        barred.extend(moved);
        let pages = branches.into_iter().filter_map(|branch| match branch.of {
            BranchOf::Page(page) => Some((branch.depth, page)),
            BranchOf::Collection(_) => None,
        });
        pages
            .filter(|(_, page)| !barred.contains(&page.id) && !page.is_read_only)
            .collect()
    }

    pub fn artefact(&self, id: Uuid) -> Option<&Artefact> {
        self.artefacts.iter().find(|artefact| artefact.id == id)
    }

    pub fn page(&self, id: Uuid) -> Option<&Page> {
        self.pages.iter().find(|page| page.id == id)
    }
}

/// Every ID that stands in a text.
pub fn ids_in(text: &str) -> impl Iterator<Item = Uuid> {
    let words = text.split(|letter: char| !letter.is_ascii_hexdigit() && letter != '-');
    words
        .filter(|word| word.len() == 36)
        .filter_map(|word| word.parse().ok())
}

fn of_artefact(artefact: &Artefact) -> Entry {
    Entry {
        target: Target::Artefact(artefact.id),
        kind: artefact.kind,
        title: artefact.title.clone(),
        is_starred: artefact.is_starred,
        edited_at: artefact.updated_at,
        edited_by: artefact.edited_by_name.clone(),
    }
}

fn of_page(page: &Page) -> Entry {
    Entry {
        target: Target::Page(page.id),
        kind: Kind::Page,
        title: page.title.clone(),
        is_starred: page.is_starred,
        edited_at: page.edited_at,
        edited_by: page.edited_by_name.clone(),
    }
}

fn newest_first(entries: impl Iterator<Item = Entry>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = entries.collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.edited_at));
    entries
}
