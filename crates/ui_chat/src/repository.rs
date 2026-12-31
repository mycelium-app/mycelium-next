//! The repository that a chat's folder comes from, and what its parts are called.

use runtime_protocol::git::Repository;

/// Its last part, such as `harvest`.
pub fn name(repository: &Repository) -> &str {
    path(repository).rsplit('/').next().unwrap_or_default()
}

/// All of it after the host, such as `sam/harvest`.
pub fn full_name(repository: &Repository) -> &str {
    path(repository)
}

/// The host and all but the last part, such as `git.example.com/sam`.
pub fn place(repository: &Repository) -> &str {
    let address = without_scheme(repository);
    address.rsplit_once('/').map_or(address, |(place, _)| place)
}

fn without_scheme(repository: &Repository) -> &str {
    let address = repository.address.trim_end_matches('/');
    address.split_once("://").map_or(address, |(_, rest)| rest)
}

fn path(repository: &Repository) -> &str {
    let address = without_scheme(repository);
    address.split_once('/').map_or("", |(_, path)| path)
}

#[cfg(test)]
mod tests {
    use runtime_protocol::{git::Repository, id::GitToolId};

    use super::{full_name, name, place};

    fn at(address: &str) -> Repository {
        Repository {
            tool: GitToolId::generate(),
            address: address.to_owned(),
        }
    }

    #[test]
    fn a_repository_is_named_by_its_last_part_and_its_owner() {
        let harvest = at("https://git.example.com/sam/harvest");
        assert_eq!(name(&harvest), "harvest");
        assert_eq!(full_name(&harvest), "sam/harvest");
        assert_eq!(place(&harvest), "git.example.com/sam");
    }

    #[test]
    fn a_subgroup_belongs_to_the_name_of_its_owner() {
        let harbour = at("https://git.example.com/studio/web/harbour");
        assert_eq!(name(&harbour), "harbour");
        assert_eq!(full_name(&harbour), "studio/web/harbour");
        assert_eq!(place(&harbour), "git.example.com/studio/web");
    }

    #[test]
    fn an_address_without_a_path_has_no_name() {
        let bare = at("https://git.example.com/");
        assert_eq!(name(&bare), "");
        assert_eq!(full_name(&bare), "");
        assert_eq!(place(&bare), "git.example.com");
    }
}
