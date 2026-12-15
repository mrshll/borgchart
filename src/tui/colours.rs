//! Root accents in the outside console's local snapshot.

use std::collections::BTreeSet;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

const ROOT_PALETTE: [u8; 8] = [39, 214, 204, 141, 43, 205, 75, 172];
pub(super) const BLOCKED_ACCENT: Color = Color::Indexed(204);
pub(super) const QUIET: Color = Color::Indexed(245);

#[derive(Default)]
pub(super) struct RootColours(Vec<String>);

impl RootColours {
    pub(super) fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let roots: BTreeSet<_> = paths.into_iter().map(root_of).collect();
        Self(roots.into_iter().map(str::to_owned).collect())
    }

    pub(super) fn style(&self, path: &str, colour: bool) -> Style {
        if !colour {
            return Style::default();
        }
        let root = root_of(path);
        // An absent root borrows the slot where it would sort without taking it.
        let rank = self
            .0
            .binary_search_by(|candidate| candidate.as_str().cmp(root))
            .unwrap_or_else(|rank| rank);
        Style::default().fg(Color::Indexed(ROOT_PALETTE[rank % ROOT_PALETTE.len()]))
    }

    pub(super) fn push_root(&self, line: &mut Line<'_>, text: &str, path: &str, colour: bool) {
        let root = root_of(path);
        if let Some(rest) = text.strip_prefix(root) {
            line.push_span(Span::styled(root.to_owned(), self.style(path, colour)));
            line.push_span(Span::raw(rest.to_owned()));
        } else if text
            .strip_suffix('…')
            .is_some_and(|head| root.starts_with(head))
        {
            line.push_span(Span::styled(text.to_owned(), self.style(path, colour)));
        } else {
            line.push_span(Span::raw(text.to_owned()));
        }
    }
}

pub(super) fn root_of(path: &str) -> &str {
    path.split_once('/').map_or(path, |(root, _)| root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_paths_and_historical_roots_do_not_take_palette_slots() {
        let paths = [
            "oak/branch",
            "elm",
            "birch",
            "ash",
            "fir",
            "cedar/twig",
            "ginkgo",
            "holly",
            "dogwood",
            "oak",
            "cedar/branch",
        ];
        let colours = RootColours::from_paths(paths);
        let reversed = RootColours::from_paths(paths.into_iter().rev());
        for (path, index) in [
            ("ash", 39),
            ("birch", 214),
            ("cedar/branch", 204),
            ("dogwood", 141),
            ("elm", 43),
            ("fir", 205),
            ("ginkgo", 75),
            ("holly", 172),
            ("oak", 39),
            ("alder", 39),
            ("cherry", 141),
            ("pine", 214),
        ] {
            assert_eq!(
                colours.style(path, true).fg,
                Some(Color::Indexed(index)),
                "{path}"
            );
            assert_eq!(
                reversed.style(path, true),
                colours.style(path, true),
                "{path}"
            );
        }
    }
}
