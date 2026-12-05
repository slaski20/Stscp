// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! Column sorting shared by both panels (port of `FileSorting.swift`). Folders always stay
//! above files; the chosen column orders each group, with the name breaking ties.

use std::cmp::Ordering;

use crate::util::natural_cmp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Modified,
    /// The fourth column: the type description locally, the permissions remotely.
    Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortOrder {
    pub key: SortKey,
    pub ascending: bool,
}

impl Default for SortOrder {
    fn default() -> Self {
        Self { key: SortKey::Name, ascending: true }
    }
}

/// `(year, month, day)`.
pub type Day = (i32, u32, u32);

pub trait Sortable {
    fn sort_name(&self) -> &str;
    fn sort_is_directory(&self) -> bool;
    fn sort_size(&self) -> Option<u64>;
    /// Any value that orders chronologically; `None` sorts before every date.
    fn sort_modified(&self, today: Day) -> Option<i64>;
    fn sort_kind(&self) -> &str;
}

pub fn sort_items<T: Sortable>(items: &mut [T], order: SortOrder) {
    let today = today();
    items.sort_by(|a, b| compare(a, b, order, today));
}

fn compare<T: Sortable>(a: &T, b: &T, order: SortOrder, today: Day) -> Ordering {
    let by_name = || natural_cmp(a.sort_name(), b.sort_name());
    let directories = b.sort_is_directory().cmp(&a.sort_is_directory());
    if directories != Ordering::Equal {
        return directories;
    }
    let primary = match order.key {
        SortKey::Name => by_name(),
        SortKey::Size => a.sort_size().cmp(&b.sort_size()),
        SortKey::Modified => a.sort_modified(today).cmp(&b.sort_modified(today)),
        SortKey::Kind => natural_cmp(a.sort_kind(), b.sort_kind()),
    }
    .then_with(by_name);
    if order.ascending {
        primary
    } else {
        primary.reverse()
    }
}

/// Turns an `ls -l` date ("Nov 13 10:15" or "Nov 13 2025") into a sortable number.
/// Times without a year are within the last six months, so a date after `today`
/// (`(year, month, day)`) belongs to the previous year.
pub fn ls_date_key(raw: &str, today: Day) -> Option<i64> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut parts = raw.split_whitespace();
    let month_name = parts.next()?;
    let month = MONTHS.iter().position(|m| m.eq_ignore_ascii_case(month_name))? as u32 + 1;
    let day: u32 = parts.next()?.parse().ok()?;
    let last = parts.next()?;
    let (year, minutes) = match last.split_once(':') {
        Some((hours, mins)) => {
            let minutes = hours.parse::<u32>().ok()? * 60 + mins.parse::<u32>().ok()?;
            // A day of slack absorbs time-zone differences between client and server.
            let (year, today_month, today_day) = today;
            let ahead = (month, day) > (today_month, today_day + 1);
            (if ahead { year - 1 } else { year }, minutes)
        }
        None => (last.parse().ok()?, 0),
    };
    Some(((i64::from(year) * 100 + i64::from(month)) * 100 + i64::from(day)) * 10_000 + i64::from(minutes))
}

/// Today's date for `ls_date_key`.
pub fn today() -> Day {
    gtk::glib::DateTime::now_local()
        .map(|now| (now.year(), now.month() as u32, now.day_of_month() as u32))
        .unwrap_or((1970, 1, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Item(&'static str, bool, Option<u64>, Option<i64>, &'static str);

    impl Sortable for Item {
        fn sort_name(&self) -> &str {
            self.0
        }
        fn sort_is_directory(&self) -> bool {
            self.1
        }
        fn sort_size(&self) -> Option<u64> {
            self.2
        }
        fn sort_modified(&self, _: Day) -> Option<i64> {
            self.3
        }
        fn sort_kind(&self) -> &str {
            self.4
        }
    }

    fn sorted(key: SortKey, ascending: bool) -> Vec<&'static str> {
        let mut items = vec![
            Item("b.txt", false, Some(10), Some(3), "Text"),
            Item("src", true, None, Some(9), "Folder"),
            Item("a.png", false, Some(300), Some(1), "Image"),
            Item("c.txt", false, Some(10), Some(2), "Text"),
            Item("docs", true, None, Some(1), "Folder"),
        ];
        sort_items(&mut items, SortOrder { key, ascending });
        items.into_iter().map(|i| i.0).collect()
    }

    #[test]
    fn folders_stay_first_in_every_order() {
        assert_eq!(sorted(SortKey::Name, true), ["docs", "src", "a.png", "b.txt", "c.txt"]);
        assert_eq!(sorted(SortKey::Name, false), ["src", "docs", "c.txt", "b.txt", "a.png"]);
        assert_eq!(sorted(SortKey::Size, true), ["docs", "src", "b.txt", "c.txt", "a.png"]);
        assert_eq!(sorted(SortKey::Size, false), ["src", "docs", "a.png", "c.txt", "b.txt"]);
        assert_eq!(sorted(SortKey::Modified, true), ["docs", "src", "a.png", "c.txt", "b.txt"]);
        assert_eq!(sorted(SortKey::Kind, true), ["docs", "src", "a.png", "b.txt", "c.txt"]);
    }

    #[test]
    fn parses_ls_dates() {
        let today = (2026, 11, 19);
        assert_eq!(ls_date_key("Nov 13 10:15", today), Some(202611130615));
        assert_eq!(ls_date_key("Dec  1 08:00", today), Some(202512010480));
        assert_eq!(ls_date_key("Nov 13  2025", today), Some(202511130000));
        assert!(ls_date_key("Nov 13 2025", today) < ls_date_key("Jan  2 09:00", today));
        assert_eq!(ls_date_key("", today), None);
        assert_eq!(ls_date_key("Foo 1 2020", today), None);
    }
}
