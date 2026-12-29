//! The lines between commits in a graph of all branches.

use workspaces_protocol::git::CommitSummary;

/// How one commit is drawn. Lanes count from 0 at the left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// The lane of the commit itself.
    pub lane: usize,
    /// The lanes whose lines come down from above to the commit.
    pub from: Vec<usize>,
    /// The lanes that its lines go to, one for each parent.
    pub to: Vec<usize>,
    /// The lanes that pass it.
    pub passing: Vec<usize>,
}

/// The commits are given with each before its parents.
pub fn rows(commits: &[CommitSummary]) -> Vec<Row> {
    let mut lanes: Vec<Option<&str>> = Vec::new();
    let rows = commits.iter().map(|commit| {
        let from = places(&lanes, |waits_for| waits_for == commit.id);
        let passing = places(&lanes, |waits_for| waits_for != commit.id);
        let lane = from.first().copied();
        let lane = lane.unwrap_or_else(|| free(&mut lanes));
        for lane in &from {
            lanes[*lane] = None;
        }

        let mut to = Vec::new();
        for (index, parent) in commit.parents.iter().enumerate() {
            let known = lanes
                .iter()
                .position(|waits| *waits == Some(parent.as_str()));
            let place = known.unwrap_or_else(|| {
                if index == 0 && lanes[lane].is_none() {
                    lane
                } else {
                    free(&mut lanes)
                }
            });
            lanes[place] = Some(parent);
            to.push(place);
        }

        Row {
            lane,
            from,
            to,
            passing,
        }
    });
    rows.collect()
}

fn places(lanes: &[Option<&str>], is_wanted: impl Fn(&str) -> bool) -> Vec<usize> {
    let used = lanes.iter().enumerate();
    used.filter(|(_, waits)| waits.is_some_and(&is_wanted))
        .map(|(place, _)| place)
        .collect()
}

/// The first lane without a line.
fn free(lanes: &mut Vec<Option<&str>>) -> usize {
    let place = lanes.iter().position(Option::is_none);
    place.unwrap_or_else(|| {
        lanes.push(None);
        lanes.len() - 1
    })
}

#[cfg(test)]
mod tests {
    use runtime_protocol::id::Timestamp;

    use super::*;

    fn commit(id: &str, parents: &[&str]) -> CommitSummary {
        CommitSummary {
            id: id.to_owned(),
            parents: parents.iter().map(|&parent| parent.to_owned()).collect(),
            title: id.to_owned(),
            author: "Sam".to_owned(),
            is_own: true,
            at: Timestamp(0),
            refs: Vec::new(),
        }
    }

    #[test]
    fn a_merge_opens_a_lane_that_closes_where_the_branch_began() {
        let commits = [
            commit("merge", &["left", "right"]),
            commit("right", &["base"]),
            commit("left", &["base"]),
            commit("base", &[]),
        ];

        let rows = rows(&commits);
        let row = |lane, from: &[usize], to: &[usize], passing: &[usize]| Row {
            lane,
            from: from.to_vec(),
            to: to.to_vec(),
            passing: passing.to_vec(),
        };
        let expected = [
            row(0, &[], &[0, 1], &[]),
            row(1, &[1], &[1], &[0]),
            row(0, &[0], &[1], &[1]),
            row(1, &[1], &[], &[]),
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn a_second_branch_starts_beside_the_first() {
        let commits = [
            commit("one", &["base"]),
            commit("two", &["base"]),
            commit("base", &[]),
        ];
        let lanes: Vec<_> = rows(&commits).iter().map(|row| row.lane).collect();
        assert_eq!(lanes, [0, 1, 0]);
    }
}
