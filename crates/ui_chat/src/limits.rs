//! What a policy lets one chat choose for itself.

use std::{collections::BTreeMap, iter};

use runtime_protocol::settings::{
    Environment, Files, FolderUse, Internet, Limit, LimitChoices, Limits,
};

const GIGABYTE: u64 = 1024;

/// A limit that a chat may change.
#[derive(Clone)]
pub struct Choice {
    pub name: &'static str,
    /// At least two. The policy's own comes first.
    pub values: Vec<Value>,
    /// The place in `values` of the one that the chat has.
    pub used: usize,
    /// `None` if it is more than on or off.
    pub is_on: Option<bool>,
}

#[derive(Clone)]
pub struct Value {
    pub name: String,
    /// All that the chat chooses, with this value.
    pub limits: LimitChoices,
}

impl Choice {
    pub fn is_changed(&self) -> bool {
        self.used != 0
    }

    /// All that the chat chooses, once a limit that is on or off is switched.
    pub fn switched(&self) -> &LimitChoices {
        &self.values[usize::from(self.used == 0)].limits
    }
}

/// Without what the policy does not offer, or has already.
pub fn offered(limits: &Limits, mut chosen: LimitChoices) -> LimitChoices {
    keep_offered(&limits.web_search, &mut chosen.web_search);
    keep_offered(&limits.internet, &mut chosen.internet);
    keep_offered(&limits.local_network, &mut chosen.local_network);
    keep_offered(&limits.files, &mut chosen.files);
    keep_offered(&limits.change_files, &mut chosen.change_files);
    keep_offered(&limits.extra_folders, &mut chosen.extra_folders);
    keep_offered(&limits.open_ports, &mut chosen.open_ports);
    keep_offered(&limits.containers, &mut chosen.containers);
    keep_offered(&limits.graphics_card, &mut chosen.graphics_card);
    keep_offered(&limits.environment, &mut chosen.environment);
    keep_offered(&limits.memory_megabytes, &mut chosen.memory_megabytes);
    keep_offered(&limits.processes, &mut chosen.processes);
    chosen
}

fn keep_offered<T: PartialEq>(limit: &Limit<T>, chosen: &mut Option<T>) {
    chosen.take_if(|chosen| *chosen == limit.value || !limit.choices.contains(chosen));
}

/// `None` if the policy fixes it.
pub fn web_search(limits: &Limits, chosen: &LimitChoices) -> Option<Choice> {
    switch("Web search", &limits.web_search, chosen, |limits| {
        &mut limits.web_search
    })
}

/// All that the policy does not fix, except web search.
pub fn others(limits: &Limits, chosen: &LimitChoices) -> Vec<Choice> {
    let choices = [
        choice(
            "Internet",
            &limits.internet,
            chosen,
            |limits| &mut limits.internet,
            internet_name,
        ),
        switch("Local network", &limits.local_network, chosen, |limits| {
            &mut limits.local_network
        }),
        choice(
            "Files it can see",
            &limits.files,
            chosen,
            |limits| &mut limits.files,
            files_name,
        ),
        switch("Change files", &limits.change_files, chosen, |limits| {
            &mut limits.change_files
        }),
        choice(
            "Extra folders",
            &limits.extra_folders,
            chosen,
            |limits| &mut limits.extra_folders,
            folders_name,
        ),
        switch("Open ports", &limits.open_ports, chosen, |limits| {
            &mut limits.open_ports
        }),
        switch("Docker and Podman", &limits.containers, chosen, |limits| {
            &mut limits.containers
        }),
        switch("Graphics card", &limits.graphics_card, chosen, |limits| {
            &mut limits.graphics_card
        }),
        choice(
            "Environment variables",
            &limits.environment,
            chosen,
            |limits| &mut limits.environment,
            environment_name,
        ),
        choice(
            "Memory",
            &limits.memory_megabytes,
            chosen,
            |limits| &mut limits.memory_megabytes,
            memory_name,
        ),
        choice(
            "Processes",
            &limits.processes,
            chosen,
            |limits| &mut limits.processes,
            processes_name,
        ),
    ];
    choices.into_iter().flatten().collect()
}

type Part<T> = fn(&mut LimitChoices) -> &mut Option<T>;

fn switch(
    name: &'static str,
    limit: &Limit<bool>,
    chosen: &LimitChoices,
    part: Part<bool>,
) -> Option<Choice> {
    let choice = choice(name, limit, chosen, part, on_off)?;
    let is_on = Some(limit.value != choice.is_changed());
    Some(Choice { is_on, ..choice })
}

fn choice<T: Clone + PartialEq>(
    name: &'static str,
    limit: &Limit<T>,
    chosen: &LimitChoices,
    part: Part<T>,
    say: fn(&T) -> String,
) -> Option<Choice> {
    let others = limit.choices.iter().filter(|value| **value != limit.value);
    let options: Vec<Option<T>> = iter::once(None).chain(others.cloned().map(Some)).collect();
    if options.len() == 1 {
        return None;
    }

    let mut limits = chosen.clone();
    let now = part(&mut limits).clone();
    let used = options.iter().position(|option| *option == now);
    let values = options.into_iter().map(|option| {
        let name = say(option.as_ref().unwrap_or(&limit.value));
        *part(&mut limits) = option;
        let limits = limits.clone();
        Value { name, limits }
    });
    Some(Choice {
        name,
        values: values.collect(),
        used: used.unwrap_or_default(),
        is_on: None,
    })
}

fn on_off(is_on: &bool) -> String {
    if *is_on { "On" } else { "Off" }.to_owned()
}

fn internet_name(internet: &Internet) -> String {
    match internet {
        Internet::Any => "Any site",
        Internet::Listed => "Listed sites",
        Internet::Off => "Off",
    }
    .to_owned()
}

fn files_name(files: &Files) -> String {
    match files {
        Files::WholeMachine => "Whole machine",
        Files::ReadOnlyOutsideFolder => "Read only outside the chat's folder",
        Files::FolderOnly => "Chat's folder only",
    }
    .to_owned()
}

fn folders_name(folders: &BTreeMap<String, FolderUse>) -> String {
    match folders.len() {
        0 => "None".to_owned(),
        1 => "1 folder".to_owned(),
        count => format!("{count} folders"),
    }
}

fn environment_name(environment: &Environment) -> String {
    match environment {
        Environment::Basic => "Basic only".to_owned(),
        Environment::Chosen(names) => format!("Basic and {} more", names.len()),
        Environment::All => "All".to_owned(),
    }
}

fn memory_name(megabytes: &Option<u64>) -> String {
    match megabytes {
        None => "No maximum".to_owned(),
        Some(megabytes) if megabytes % GIGABYTE == 0 => format!("{} GB", megabytes / GIGABYTE),
        Some(megabytes) => format!("{megabytes} MB"),
    }
}

fn processes_name(processes: &Option<u32>) -> String {
    processes.map_or("No maximum".to_owned(), |processes| processes.to_string())
}
