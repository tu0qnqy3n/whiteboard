//! Objects that act as one.

use std::collections::HashMap;

use crate::{geometry::Rect, store::Item};

/// A group, or an object without one.
#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub group: Option<u64>,
    pub ids: Vec<u64>,
    pub rect: Rect,
}

/// In the order of the first object of each one.
pub fn units(items: &[Item]) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    let mut groups = HashMap::new();
    for item in items {
        if let Some(group) = item.group {
            let index = *groups.entry(group).or_insert(units.len());
            if let Some(unit) = units.get_mut(index) {
                unit.ids.push(item.id);
                unit.rect = unit.rect.union(item.rect);
                continue;
            }
        }
        units.push(Unit {
            group: item.group,
            ids: vec![item.id],
            rect: item.rect,
        });
    }
    units
}

/// The unit an object belongs to.
pub fn unit_of(items: &[Item], id: u64) -> Option<Unit> {
    units(items).into_iter().find(|unit| unit.ids.contains(&id))
}

/// Joins objects, and all of the groups they are in, into one group.
/// Returns false when they already are one unit.
pub fn join(items: &mut [Item], ids: &[u64]) -> bool {
    let joined: Vec<Unit> = units(items)
        .into_iter()
        .filter(|unit| unit.ids.iter().any(|id| ids.contains(id)))
        .collect();
    if joined.len() < 2 {
        return false;
    }
    let group = items.iter().filter_map(|item| item.group).max();
    let group = group.map_or(1, |last| last.saturating_add(1));
    for item in items {
        if joined.iter().any(|unit| unit.ids.contains(&item.id)) {
            item.group = Some(group);
        }
    }
    true
}

/// Takes the groups of these objects apart. Returns false when they are in none.
pub fn split(items: &mut [Item], ids: &[u64]) -> bool {
    let groups: Vec<u64> = items
        .iter()
        .filter(|item| ids.contains(&item.id))
        .filter_map(|item| item.group)
        .collect();
    for item in items {
        if item.group.is_some_and(|group| groups.contains(&group)) {
            item.group = None;
        }
    }
    !groups.is_empty()
}

/// Frees the last object of a group whose other ones were deleted.
pub fn dissolve_small(items: &mut [Item]) {
    let alone: Vec<u64> = units(items)
        .iter()
        .filter(|unit| unit.group.is_some() && unit.ids.len() < 2)
        .flat_map(|unit| unit.ids.clone())
        .collect();
    split(items, &alone);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Kind;

    /// One object of 10 x 10 every 20 from the left, with these groups.
    fn items(groups: &[Option<u64>]) -> Vec<Item> {
        let item = |(i, group): (usize, &Option<u64>)| Item {
            id: i as u64 + 1,
            kind: Kind::Text {
                text: "a".into(),
                spans: Vec::new(),
            },
            rect: Rect::new(i as f32 * 20.0, 0.0, 10.0, 10.0),
            added_at: 0,
            size: None,
            group: *group,
        };
        groups.iter().enumerate().map(item).collect()
    }

    fn groups(items: &[Item]) -> Vec<Option<u64>> {
        items.iter().map(|item| item.group).collect()
    }

    #[test]
    fn a_group_is_one_unit() {
        let items = items(&[Some(1), None, Some(1)]);
        let units = units(&items);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].ids, [1, 3]);
        assert_eq!(units[0].rect, Rect::new(0.0, 0.0, 50.0, 10.0));
        assert_eq!(unit_of(&items, 3), Some(units[0].clone()));
        assert_eq!(unit_of(&items, 9), None);
    }

    #[test]
    fn joining_and_splitting() {
        for (before, ids, joined, after) in [
            (
                vec![None, None, None],
                vec![1, 3],
                true,
                vec![Some(1), None, Some(1)],
            ),
            // A group joins as a whole.
            (
                vec![Some(1), Some(1), None],
                vec![2, 3],
                true,
                vec![Some(2); 3],
            ),
            (vec![Some(1), Some(1)], vec![1, 2], false, vec![Some(1); 2]),
            (vec![None, None], vec![1], false, vec![None; 2]),
            (vec![None], vec![], false, vec![None]),
        ] {
            let mut items = items(&before);
            assert_eq!(join(&mut items, &ids), joined);
            assert_eq!(groups(&items), after);
        }
        let mut items = items(&[Some(1), Some(1), Some(2), Some(2), None]);
        assert!(!split(&mut items, &[5]));
        assert!(split(&mut items, &[1]));
        assert_eq!(groups(&items), [None, None, Some(2), Some(2), None]);
    }

    #[test]
    fn a_group_needs_two_objects() {
        let mut items = items(&[Some(1), Some(2), Some(2), None]);
        dissolve_small(&mut items);
        assert_eq!(groups(&items), [None, Some(2), Some(2), None]);
    }
}
