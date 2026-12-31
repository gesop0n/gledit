//! 画面分割のペインと、その配置を表す二分木（ADR-0021）。

/// ペインの識別子。閉じたペインの番号は使い回さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneId(pub u64);

/// 分割の向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// 上下に分ける（`:split`）。
    Horizontal,
    /// 左右に分ける（`:vsplit`）。
    Vertical,
}

/// `Ctrl+w h` / `j` / `k` / `l` で移る向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneDirection {
    Left,
    Down,
    Up,
    Right,
}

/// ペイン全体の幅と高さを1とした矩形。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// 浮動小数点数の誤差を含んでいても、同じ境界線とみなす差。
const EDGE_TOLERANCE: f32 = 1e-4;

impl PaneRect {
    const FULL: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };

    fn split(self, axis: SplitAxis, ratio: f32) -> (Self, Self) {
        match axis {
            SplitAxis::Horizontal => {
                let height = self.height * ratio;
                let first = Self { height, ..self };
                let second = Self {
                    y: self.y + height,
                    height: self.height - height,
                    ..self
                };
                (first, second)
            }
            SplitAxis::Vertical => {
                let width = self.width * ratio;
                let first = Self { width, ..self };
                let second = Self {
                    x: self.x + width,
                    width: self.width - width,
                    ..self
                };
                (first, second)
            }
        }
    }

    /// `other` が `direction` 側で接している長さ。接していなければ `None`。
    fn contact(self, other: Self, direction: PaneDirection) -> Option<f32> {
        let (edge, other_edge) = match direction {
            PaneDirection::Left => (self.x, other.x + other.width),
            PaneDirection::Right => (self.x + self.width, other.x),
            PaneDirection::Up => (self.y, other.y + other.height),
            PaneDirection::Down => (self.y + self.height, other.y),
        };
        if (edge - other_edge).abs() > EDGE_TOLERANCE {
            return None;
        }
        let overlap = match direction {
            PaneDirection::Left | PaneDirection::Right => {
                (self.y + self.height).min(other.y + other.height) - self.y.max(other.y)
            }
            PaneDirection::Up | PaneDirection::Down => {
                (self.x + self.width).min(other.x + other.width) - self.x.max(other.x)
            }
        };
        (overlap > EDGE_TOLERANCE).then_some(overlap)
    }
}

/// ペインの配置。
#[derive(Debug, Clone, PartialEq)]
pub enum PaneTree {
    Leaf(PaneId),
    Split {
        axis: SplitAxis,
        /// `first` が占める割合。
        ratio: f32,
        /// 左か上のペイン。
        first: Box<PaneTree>,
        /// 右か下のペイン。
        second: Box<PaneTree>,
    },
}

impl PaneTree {
    /// 左上から順に並べたペイン。`Ctrl+w w` はこの順に巡回する。
    pub fn panes(&self) -> Vec<PaneId> {
        self.layout().into_iter().map(|(pane, _)| pane).collect()
    }

    /// 各ペインの矩形。順序は [`Self::panes`] と同じ。
    pub fn layout(&self) -> Vec<(PaneId, PaneRect)> {
        let mut rects = Vec::new();
        self.place(PaneRect::FULL, &mut rects);
        rects
    }

    fn place(&self, rect: PaneRect, rects: &mut Vec<(PaneId, PaneRect)>) {
        match self {
            Self::Leaf(pane) => rects.push((*pane, rect)),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let (first_rect, second_rect) = rect.split(*axis, *ratio);
                first.place(first_rect, rects);
                second.place(second_rect, rects);
            }
        }
    }

    /// `from` の `direction` 側で接するペインのうち、接する長さが最も長いもの。同じ長さなら
    /// [`Self::panes`] で先のもの。
    pub fn neighbor(&self, from: PaneId, direction: PaneDirection) -> Option<PaneId> {
        let layout = self.layout();
        let &(_, rect) = layout.iter().find(|(pane, _)| *pane == from)?;
        let mut best: Option<(PaneId, f32)> = None;
        for (pane, other) in layout {
            if pane == from {
                continue;
            }
            let Some(contact) = rect.contact(other, direction) else {
                continue;
            };
            if best.is_none_or(|(_, longest)| contact > longest + EDGE_TOLERANCE) {
                best = Some((pane, contact));
            }
        }
        best.map(|(pane, _)| pane)
    }

    /// `Ctrl+w w` で `from` の次に移るペイン。
    pub fn next(&self, from: PaneId) -> PaneId {
        let panes = self.panes();
        panes
            .iter()
            .position(|&pane| pane == from)
            .map_or(from, |index| panes[(index + 1) % panes.len()])
    }

    /// `target` を2つに分け、`new` を左か上に置く（Vimの既定の配置）。
    pub(crate) fn split(&mut self, target: PaneId, axis: SplitAxis, new: PaneId) {
        match self {
            Self::Leaf(pane) if *pane == target => {
                *self = Self::Split {
                    axis,
                    ratio: 0.5,
                    first: Box::new(Self::Leaf(new)),
                    second: Box::new(Self::Leaf(target)),
                };
            }
            Self::Leaf(_) => {}
            Self::Split { first, second, .. } => {
                first.split(target, axis, new);
                second.split(target, axis, new);
            }
        }
    }

    /// `pane` を取り除き、空いた場所に接するペインを返す。`pane` がないか唯一のペインなら、
    /// 何もせず `None`。
    pub(crate) fn remove(&mut self, pane: PaneId) -> Option<PaneId> {
        let Self::Split {
            axis,
            first,
            second,
            ..
        } = self
        else {
            return None;
        };
        let axis = *axis;
        let removed_first = matches!(**first, Self::Leaf(id) if id == pane);
        if !removed_first && !matches!(**second, Self::Leaf(id) if id == pane) {
            return first.remove(pane).or_else(|| second.remove(pane));
        }
        let sibling = if removed_first { second } else { first };
        let sibling = std::mem::replace(&mut **sibling, Self::Leaf(pane));
        let next = sibling.edge(axis, !removed_first);
        *self = sibling;
        Some(next)
    }

    /// `axis` の方向で端にあるペイン。`last` は右端か下端。
    fn edge(&self, axis: SplitAxis, last: bool) -> PaneId {
        match self {
            Self::Leaf(pane) => *pane,
            Self::Split {
                axis: split,
                first,
                second,
                ..
            } => {
                let side = if *split == axis && last {
                    second
                } else {
                    first
                };
                side.edge(axis, last)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(id: u64) -> Box<PaneTree> {
        Box::new(PaneTree::Leaf(PaneId(id)))
    }

    fn split(axis: SplitAxis, first: Box<PaneTree>, second: Box<PaneTree>) -> Box<PaneTree> {
        Box::new(PaneTree::Split {
            axis,
            ratio: 0.5,
            first,
            second,
        })
    }

    /// 左に1、右の上に2、右の下を左右に分けて3と4を並べる。
    fn nested() -> PaneTree {
        use SplitAxis::{Horizontal, Vertical};
        *split(
            Vertical,
            leaf(1),
            split(Horizontal, leaf(2), split(Vertical, leaf(3), leaf(4))),
        )
    }

    #[test]
    fn neighbors_follow_the_position_on_screen_across_nested_splits() {
        use PaneDirection::{Down, Left, Right, Up};
        let tree = nested();
        for (from, direction, expected) in [
            (1, Right, Some(2)),
            (2, Left, Some(1)),
            (2, Down, Some(3)),
            (3, Up, Some(2)),
            (4, Up, Some(2)),
            (3, Right, Some(4)),
            (4, Left, Some(3)),
            (3, Left, Some(1)),
            (1, Left, None),
            (1, Up, None),
            (4, Right, None),
            (4, Down, None),
        ] {
            assert_eq!(
                tree.neighbor(PaneId(from), direction),
                expected.map(PaneId),
                "{from} {direction:?}"
            );
        }
    }

    #[test]
    fn the_cycle_order_runs_from_the_top_left_and_wraps_around() {
        let tree = nested();
        let visited: Vec<u64> =
            std::iter::successors(Some(PaneId(1)), |&pane| Some(tree.next(pane)))
                .take(5)
                .map(|pane| pane.0)
                .collect();
        assert_eq!(visited, [1, 2, 3, 4, 1]);
    }

    #[test]
    fn the_layout_divides_the_space_by_the_ratio_of_each_split() {
        let tree = PaneTree::Split {
            axis: SplitAxis::Vertical,
            ratio: 0.25,
            first: leaf(1),
            second: split(SplitAxis::Horizontal, leaf(2), leaf(3)),
        };
        let rect = |x, y, width, height| PaneRect {
            x,
            y,
            width,
            height,
        };
        assert_eq!(
            tree.layout(),
            [
                (PaneId(1), rect(0.0, 0.0, 0.25, 1.0)),
                (PaneId(2), rect(0.25, 0.0, 0.75, 0.5)),
                (PaneId(3), rect(0.25, 0.5, 0.75, 0.5)),
            ]
        );
    }
}
