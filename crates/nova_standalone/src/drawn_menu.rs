//! Menus the app draws itself, for Linux, where it links no toolkit: where a menu bar's
//! titles and an open menu's rows go, and what the pointer and keys do to open menus. The
//! window system's side (`platform::linux`) draws what is laid out here, in windows of its
//! own, and feeds it the events. Coordinates are pixels, a menu's frame on the screen.

#![cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Linux's; compiled elsewhere for its tests")
)]

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Rect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl Rect {
    pub(crate) fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    fn right(self) -> i32 {
        self.x + self.width
    }

    fn bottom(self) -> i32 {
        self.y + self.height
    }
}

/// One row of a drawn menu.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Row<A> {
    /// Greyed out when it has no action (a heading, a note, a menu's text).
    Item {
        title: String,
        /// The key that does the same, shown at the right ("Ctrl+O").
        shortcut: Option<&'static str>,
        checked: bool,
        action: Option<A>,
    },
    Separator,
    Submenu {
        title: String,
        rows: Vec<Row<A>>,
    },
    /// A line of a notice's text: drawn plainly, never chosen.
    Text(String),
}

impl<A> Row<A> {
    pub(crate) fn item(title: impl Into<String>, checked: bool, action: A) -> Self {
        Self::Item {
            title: title.into(),
            shortcut: None,
            checked,
            action: Some(action),
        }
    }

    #[cfg(test)]
    pub(crate) fn label(title: impl Into<String>) -> Self {
        Self::Item {
            title: title.into(),
            shortcut: None,
            checked: false,
            action: None,
        }
    }

    /// Whether the pointer or the arrow keys can land on it.
    fn is_active(&self) -> bool {
        match self {
            Self::Item { action, .. } => action.is_some(),
            Self::Separator | Self::Text(_) => false,
            Self::Submenu { .. } => true,
        }
    }
}

/// The menus' sizes at a scale (the desktop's, `Xft.dpi` over 96).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Metrics {
    pub(crate) scale: f64,
}

impl Metrics {
    fn px(self, points: f64) -> i32 {
        (points * self.scale).round().max(1.0) as i32
    }

    pub(crate) fn bar_height(self) -> i32 {
        self.px(26.0)
    }

    pub(crate) fn row_height(self) -> i32 {
        self.px(24.0)
    }

    pub(crate) fn separator_height(self) -> i32 {
        self.px(9.0)
    }

    /// Space at each side of a bar title, and around a menu's text.
    pub(crate) fn padding(self) -> i32 {
        self.px(10.0)
    }

    /// The column for ticks at a menu's left.
    pub(crate) fn check_width(self) -> i32 {
        self.px(22.0)
    }

    /// The column for a submenu's arrow at a menu's right.
    pub(crate) fn arrow_width(self) -> i32 {
        self.px(18.0)
    }

    /// Between an item's title and its shortcut.
    fn shortcut_gap(self) -> i32 {
        self.px(28.0)
    }

    /// The font's size in pixels.
    pub(crate) fn font_pixels(self) -> i32 {
        self.px(13.0)
    }

    /// The widest a menu's text is before it wraps (a notice's).
    pub(crate) fn text_width(self) -> i32 {
        self.px(420.0)
    }
}

/// The menu bar's titles, left to right, in the bar's own coordinates.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BarLayout {
    pub(crate) titles: Vec<(String, Rect)>,
}

impl BarLayout {
    pub(crate) fn new(
        titles: impl IntoIterator<Item = String>,
        measure: &dyn Fn(&str) -> i32,
        metrics: Metrics,
    ) -> Self {
        let mut x = metrics.padding() / 2;
        let titles = titles
            .into_iter()
            .map(|title| {
                let width = measure(&title) + 2 * metrics.padding();
                let rect = Rect {
                    x,
                    y: 0,
                    width,
                    height: metrics.bar_height(),
                };
                x += width;
                (title, rect)
            })
            .collect();
        Self { titles }
    }

    /// The title at `(x, y)` in the bar.
    pub(crate) fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.titles.iter().position(|(_, rect)| rect.contains(x, y))
    }
}

/// Where a menu opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchor {
    /// Below a bar title (its frame on the screen).
    Below(Rect),
    /// Beside a row that opens it (the row's frame on the screen).
    Beside(Rect),
    /// At a point: a context menu, or a notice centred there.
    At { x: i32, y: i32, centred: bool },
}

/// An open menu: its rows, where it is on the screen, and where each row is in it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Panel<A> {
    pub(crate) rows: Vec<Row<A>>,
    pub(crate) frame: Rect,
    /// Each row's place, in the panel's own coordinates.
    pub(crate) row_rects: Vec<Rect>,
    /// The row under the pointer or chosen with the keys.
    pub(crate) hovered: Option<usize>,
}

impl<A> Panel<A> {
    fn new(
        rows: Vec<Row<A>>,
        anchor: Anchor,
        measure: &dyn Fn(&str) -> i32,
        metrics: Metrics,
        screen: Rect,
    ) -> Self {
        let border = 1;
        let mut title_width = 0;
        let mut shortcut_width = 0;
        let mut has_submenu = false;
        for row in &rows {
            match row {
                Row::Item {
                    title, shortcut, ..
                } => {
                    title_width = title_width.max(measure(title));
                    if let Some(shortcut) = shortcut {
                        shortcut_width = shortcut_width.max(measure(shortcut));
                    }
                }
                Row::Submenu { title, .. } => {
                    title_width = title_width.max(measure(title));
                    has_submenu = true;
                }
                Row::Text(text) => title_width = title_width.max(measure(text)),
                Row::Separator => {}
            }
        }
        let shortcut_column = if shortcut_width > 0 {
            metrics.shortcut_gap() + shortcut_width
        } else {
            0
        };
        let arrow_column = if has_submenu {
            metrics.arrow_width()
        } else {
            metrics.padding()
        };
        let width = border * 2
            + metrics.check_width()
            + title_width
            + shortcut_column
            + arrow_column
            + metrics.padding();
        let mut y = border + metrics.px(3.0);
        let row_rects = rows
            .iter()
            .map(|row| {
                let height = if matches!(row, Row::Separator) {
                    metrics.separator_height()
                } else {
                    metrics.row_height()
                };
                let rect = Rect {
                    x: border,
                    y,
                    width: width - 2 * border,
                    height,
                };
                y += height;
                rect
            })
            .collect();
        let height = y + metrics.px(3.0) + border;
        let frame = place(anchor, width.max(metrics.px(80.0)), height, screen);
        Self {
            rows,
            frame,
            row_rects,
            hovered: None,
        }
    }

    /// The row at `(x, y)` on the screen.
    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.frame.contains(x, y) {
            return None;
        }
        let (x, y) = (x - self.frame.x, y - self.frame.y);
        self.row_rects.iter().position(|rect| rect.contains(x, y))
    }

    /// Row `index`'s frame on the screen.
    fn row_on_screen(&self, index: usize) -> Rect {
        let rect = self.row_rects.get(index).copied().unwrap_or_default();
        Rect {
            x: rect.x + self.frame.x,
            y: rect.y + self.frame.y,
            ..rect
        }
    }

    /// The next active row from the hovered one, `step` at a time, wrapping around.
    fn next_active(&self, step: isize) -> Option<usize> {
        let count = self.rows.len() as isize;
        if count == 0 {
            return None;
        }
        let start = self
            .hovered
            .map_or(if step > 0 { -1 } else { count }, |index| index as isize);
        (1..=count)
            .map(|offset| (start + step * offset).rem_euclid(count) as usize)
            .find(|&index| self.rows[index].is_active())
    }
}

/// A `width` × `height` menu's frame for `anchor`, moved or flipped to stay on `screen`.
fn place(anchor: Anchor, width: i32, height: i32, screen: Rect) -> Rect {
    let (x, y) = match anchor {
        Anchor::Below(title) => {
            let below = title.bottom();
            let y = if below + height > screen.bottom() && title.y - height >= screen.y {
                title.y - height
            } else {
                below
            };
            (title.x, y)
        }
        Anchor::Beside(row) => {
            let x = if row.right() + width > screen.right() && row.x - width >= screen.x {
                row.x - width
            } else {
                row.right()
            };
            (x, row.y - 1)
        }
        Anchor::At {
            x,
            y,
            centred: true,
        } => (x - width / 2, y - height / 2),
        Anchor::At { x, y, .. } => {
            let y = if y + height > screen.bottom() && y - height >= screen.y {
                y - height
            } else {
                y
            };
            (x, y)
        }
    };
    let x = x.min(screen.right() - width).max(screen.x);
    let y = y.min(screen.bottom() - height).max(screen.y);
    Rect {
        x,
        y,
        width,
        height,
    }
}

/// A key the open menus answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Escape,
}

/// What an event did to the open menus.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outcome<A> {
    /// Nothing changed.
    Nothing,
    /// Which rows are highlighted, or which menus are open, changed: draw them again.
    Changed,
    /// Close every menu.
    Close,
    /// An item was chosen: close every menu and do it.
    Chosen(A),
    /// The keys moved to the bar's next (1) or previous (-1) menu.
    SwitchBar(i32),
}

/// The open menus, outermost first: a bar menu or a context menu, and the submenus opened
/// from it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MenuStack<A> {
    pub(crate) panels: Vec<Panel<A>>,
    metrics: Metrics,
    screen: Rect,
}

impl<A: Clone> MenuStack<A> {
    /// Opens `rows` at `anchor` on `screen`.
    pub(crate) fn open(
        rows: Vec<Row<A>>,
        anchor: Anchor,
        measure: &dyn Fn(&str) -> i32,
        metrics: Metrics,
        screen: Rect,
    ) -> Self {
        Self {
            panels: vec![Panel::new(rows, anchor, measure, metrics, screen)],
            metrics,
            screen,
        }
    }

    /// Whether `(x, y)` is on one of the open menus.
    pub(crate) fn covers(&self, x: i32, y: i32) -> bool {
        self.panels.iter().any(|panel| panel.frame.contains(x, y))
    }

    /// The innermost menu at `(x, y)`, with the row there.
    fn hit(&self, x: i32, y: i32) -> Option<(usize, Option<usize>)> {
        (0..self.panels.len())
            .rev()
            .find(|&depth| self.panels[depth].frame.contains(x, y))
            .map(|depth| (depth, self.panels[depth].row_at(x, y)))
    }

    /// Highlights `row` of menu `depth`, closing the menus opened beyond it, and opens the
    /// row's submenu when it has one. True when anything changed.
    fn hover(&mut self, depth: usize, row: Option<usize>, measure: &dyn Fn(&str) -> i32) -> bool {
        if self.panels.len() > depth + 1 && self.panels[depth].hovered == row {
            // Its submenu is open already.
            return false;
        }
        let before = (self.panels[depth].hovered, self.panels.len());
        self.panels.truncate(depth + 1);
        let row = row.filter(|&index| self.panels[depth].rows[index].is_active());
        self.panels[depth].hovered = row;
        if let Some(index) = row {
            self.open_submenu(depth, index, measure);
        }
        before != (self.panels[depth].hovered, self.panels.len())
    }

    fn open_submenu(&mut self, depth: usize, index: usize, measure: &dyn Fn(&str) -> i32) {
        let panel = &self.panels[depth];
        if let Some(Row::Submenu { rows, .. }) = panel.rows.get(index) {
            let anchor = Anchor::Beside(panel.row_on_screen(index));
            let submenu = Panel::new(rows.clone(), anchor, measure, self.metrics, self.screen);
            self.panels.push(submenu);
        }
    }

    /// The pointer moved to `(x, y)` on the screen.
    pub(crate) fn pointer_moved(
        &mut self,
        x: i32,
        y: i32,
        measure: &dyn Fn(&str) -> i32,
    ) -> Outcome<A> {
        match self.hit(x, y) {
            Some((depth, row)) => {
                if self.hover(depth, row, measure) {
                    Outcome::Changed
                } else {
                    Outcome::Nothing
                }
            }
            // Off every menu, the innermost drops its highlight; open submenus stay.
            None => match self.panels.last_mut() {
                Some(panel) if panel.hovered.is_some() => {
                    panel.hovered = None;
                    Outcome::Changed
                }
                _ => Outcome::Nothing,
            },
        }
    }

    /// A button was pressed at `(x, y)`: off the menus, they close. The caller checks the
    /// bar first.
    pub(crate) fn pressed(&self, x: i32, y: i32) -> Outcome<A> {
        if self.covers(x, y) {
            Outcome::Nothing
        } else {
            Outcome::Close
        }
    }

    /// A button was released at `(x, y)`: an item there is chosen.
    pub(crate) fn released(&self, x: i32, y: i32) -> Outcome<A> {
        match self.hit(x, y) {
            Some((depth, Some(row))) => match &self.panels[depth].rows[row] {
                Row::Item {
                    action: Some(action),
                    ..
                } => Outcome::Chosen(action.clone()),
                _ => Outcome::Nothing,
            },
            _ => Outcome::Nothing,
        }
    }

    /// A key, for the innermost menu.
    pub(crate) fn key(&mut self, key: MenuKey, measure: &dyn Fn(&str) -> i32) -> Outcome<A> {
        let Some(depth) = self.panels.len().checked_sub(1) else {
            return Outcome::Close;
        };
        let panel = &self.panels[depth];
        match key {
            MenuKey::Up | MenuKey::Down => {
                let step = if key == MenuKey::Down { 1 } else { -1 };
                match panel.next_active(step) {
                    Some(index) => {
                        self.panels[depth].hovered = Some(index);
                        Outcome::Changed
                    }
                    None => Outcome::Nothing,
                }
            }
            MenuKey::Right | MenuKey::Enter => {
                let hovered = panel
                    .hovered
                    .and_then(|index| panel.rows.get(index).map(|row| (index, row)));
                match hovered {
                    Some((index, Row::Submenu { .. })) => {
                        self.open_submenu(depth, index, measure);
                        let opened = self.panels.len() - 1;
                        self.panels[opened].hovered = self.panels[opened].next_active(1);
                        Outcome::Changed
                    }
                    Some((
                        _,
                        Row::Item {
                            action: Some(action),
                            ..
                        },
                    )) if key == MenuKey::Enter => Outcome::Chosen(action.clone()),
                    _ if key == MenuKey::Right && depth == 0 => Outcome::SwitchBar(1),
                    _ => Outcome::Nothing,
                }
            }
            MenuKey::Left if depth > 0 => {
                self.panels.truncate(depth);
                Outcome::Changed
            }
            MenuKey::Left => Outcome::SwitchBar(-1),
            MenuKey::Escape if depth > 0 => {
                self.panels.truncate(depth);
                Outcome::Changed
            }
            MenuKey::Escape => Outcome::Close,
        }
    }

    /// Highlights the first row the keys can land on (a menu opened from the keyboard).
    pub(crate) fn hover_first(&mut self) {
        if let Some(panel) = self.panels.first_mut() {
            panel.hovered = panel.next_active(1);
        }
    }
}

/// `text` in lines no wider than `width`, broken at spaces (a word wider than that has a
/// line of its own), its own line breaks kept.
pub(crate) fn wrap(text: &str, width: i32, measure: &dyn Fn(&str) -> i32) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split(' ').filter(|word| !word.is_empty()) {
            let joined = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if !line.is_empty() && measure(&joined) > width {
                lines.push(std::mem::replace(&mut line, word.to_string()));
            } else {
                line = joined;
            }
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character 7 pixels wide.
    fn measure(text: &str) -> i32 {
        text.chars().count() as i32 * 7
    }

    const METRICS: Metrics = Metrics { scale: 1.0 };
    const SCREEN: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn rows() -> Vec<Row<u32>> {
        vec![
            Row::item("Load", false, 1),
            Row::Separator,
            Row::label("Heading"),
            Row::Submenu {
                title: "More".into(),
                rows: vec![Row::item("Inner", true, 2), Row::item("Other", false, 3)],
            },
            Row::item("Last", false, 4),
        ]
    }

    fn open_at(x: i32, y: i32) -> MenuStack<u32> {
        MenuStack::open(
            rows(),
            Anchor::At {
                x,
                y,
                centred: false,
            },
            &measure,
            METRICS,
            SCREEN,
        )
    }

    /// The centre of row `row` of menu `depth`, on the screen.
    fn centre(stack: &MenuStack<u32>, depth: usize, row: usize) -> (i32, i32) {
        let rect = stack.panels[depth].row_on_screen(row);
        (rect.x + rect.width / 2, rect.y + rect.height / 2)
    }

    #[test]
    fn bar_titles_go_left_to_right_and_are_hit_where_drawn() {
        let bar = BarLayout::new(["File".to_string(), "Audio".to_string()], &measure, METRICS);
        let (file, audio) = (bar.titles[0].1, bar.titles[1].1);
        assert_eq!(file.x, 5);
        assert_eq!(file.width, 28 + 20);
        assert_eq!(audio.x, file.x + file.width);
        assert_eq!(bar.hit(file.x + 1, 3), Some(0));
        assert_eq!(bar.hit(audio.x + 1, 3), Some(1));
        assert_eq!(bar.hit(audio.right() + 1, 3), None);
    }

    #[test]
    fn rows_stack_down_a_menu_sized_to_its_widest_title() {
        let stack = open_at(100, 100);
        let panel = &stack.panels[0];
        assert_eq!(panel.frame.x, 100);
        assert_eq!(panel.row_rects[0].height, METRICS.row_height());
        assert_eq!(panel.row_rects[1].height, METRICS.separator_height());
        assert_eq!(
            panel.row_rects[1].y,
            panel.row_rects[0].y + panel.row_rects[0].height
        );
        // "Heading" is the widest title; a submenu adds the arrow column.
        let expected = 2 + METRICS.check_width() + 49 + METRICS.arrow_width() + METRICS.padding();
        assert_eq!(panel.frame.width, expected);
    }

    #[test]
    fn a_menu_stays_on_the_screen() {
        let stack = open_at(1900, 1070);
        let frame = stack.panels[0].frame;
        assert!(frame.right() <= SCREEN.right());
        assert!(frame.bottom() <= SCREEN.bottom());
        // Opened upwards from the point, not pushed over it.
        assert_eq!(frame.bottom(), 1070);

        let below = place(
            Anchor::Below(Rect {
                x: 10,
                y: 1060,
                width: 40,
                height: 20,
            }),
            100,
            200,
            SCREEN,
        );
        assert_eq!((below.x, below.bottom()), (10, 1060));
    }

    #[test]
    fn a_submenu_opens_beside_its_row_or_on_the_left_near_the_edge() {
        let mut stack = open_at(100, 100);
        let (x, y) = centre(&stack, 0, 3);
        assert_eq!(stack.pointer_moved(x, y, &measure), Outcome::Changed);
        assert_eq!(stack.panels.len(), 2);
        assert_eq!(stack.panels[1].frame.x, stack.panels[0].frame.right() - 1);

        let mut edge = open_at(1800, 100);
        let (x, y) = centre(&edge, 0, 3);
        edge.pointer_moved(x, y, &measure);
        assert!(edge.panels[1].frame.right() <= edge.panels[0].frame.x + 1);
    }

    #[test]
    fn the_pointer_highlights_active_rows_and_releasing_chooses_an_item() {
        let mut stack = open_at(100, 100);
        let (x, y) = centre(&stack, 0, 0);
        stack.pointer_moved(x, y, &measure);
        assert_eq!(stack.panels[0].hovered, Some(0));
        assert_eq!(stack.released(x, y), Outcome::Chosen(1));

        // A heading and a separator can't be highlighted or chosen.
        let (x, y) = centre(&stack, 0, 2);
        stack.pointer_moved(x, y, &measure);
        assert_eq!(stack.panels[0].hovered, None);
        assert_eq!(stack.released(x, y), Outcome::Nothing);

        // Into the submenu: its item is chosen; moving back to another row closes it.
        let (x, y) = centre(&stack, 0, 3);
        stack.pointer_moved(x, y, &measure);
        let (x, y) = centre(&stack, 1, 1);
        stack.pointer_moved(x, y, &measure);
        assert_eq!(stack.panels[1].hovered, Some(1));
        assert_eq!(stack.released(x, y), Outcome::Chosen(3));
        let (x, y) = centre(&stack, 0, 4);
        stack.pointer_moved(x, y, &measure);
        assert_eq!(stack.panels.len(), 1);
    }

    #[test]
    fn a_press_off_the_menus_closes_them() {
        let stack = open_at(100, 100);
        assert_eq!(stack.pressed(10, 10), Outcome::Close);
        let (x, y) = centre(&stack, 0, 0);
        assert_eq!(stack.pressed(x, y), Outcome::Nothing);
    }

    #[test]
    fn the_keys_move_over_active_rows_open_submenus_and_choose() {
        let mut stack = open_at(100, 100);
        assert_eq!(stack.key(MenuKey::Down, &measure), Outcome::Changed);
        assert_eq!(stack.panels[0].hovered, Some(0));
        stack.key(MenuKey::Down, &measure);
        // The separator and the heading are skipped.
        assert_eq!(stack.panels[0].hovered, Some(3));
        assert_eq!(stack.key(MenuKey::Right, &measure), Outcome::Changed);
        assert_eq!(stack.panels.len(), 2);
        assert_eq!(stack.panels[1].hovered, Some(0));
        assert_eq!(stack.key(MenuKey::Enter, &measure), Outcome::Chosen(2));
        assert_eq!(stack.key(MenuKey::Left, &measure), Outcome::Changed);
        assert_eq!(stack.panels.len(), 1);
        stack.key(MenuKey::Down, &measure);
        stack.key(MenuKey::Down, &measure);
        // Wrapped around to the first row.
        assert_eq!(stack.panels[0].hovered, Some(0));
        stack.key(MenuKey::Up, &measure);
        assert_eq!(stack.panels[0].hovered, Some(4));
        assert_eq!(stack.key(MenuKey::Right, &measure), Outcome::SwitchBar(1));
        assert_eq!(stack.key(MenuKey::Left, &measure), Outcome::SwitchBar(-1));
        assert_eq!(stack.key(MenuKey::Escape, &measure), Outcome::Close);
    }

    #[test]
    fn escape_closes_the_innermost_menu_first() {
        let mut stack = open_at(100, 100);
        stack.panels[0].hovered = Some(3);
        stack.key(MenuKey::Right, &measure);
        assert_eq!(stack.key(MenuKey::Escape, &measure), Outcome::Changed);
        assert_eq!(stack.panels.len(), 1);
    }

    #[test]
    fn text_wraps_at_spaces_and_keeps_its_line_breaks() {
        assert_eq!(
            wrap("one two three\nfour", 7 * 8, &measure),
            ["one two", "three", "four"]
        );
        assert_eq!(wrap("unbreakableword", 21, &measure), ["unbreakableword"]);
        assert_eq!(wrap("", 100, &measure), [""]);
    }
}
