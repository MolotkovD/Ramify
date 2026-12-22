//! In-memory cards, links and accepted link-drag lifecycle for one board.

use crate::canvas::{Camera, Point, Rect, topmost_at};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragId(u64);

#[derive(Debug, PartialEq)]
pub struct Card {
    pub id: NodeId,
    pub url: String,
    pub bounds: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub source: NodeId,
    pub target: NodeId,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DragOutcome {
    Dropped { target: NodeId },
    Cancelled,
}

/// Returned only by the operation that consumes the accepted gesture.
#[derive(Debug, PartialEq, Eq)]
pub struct DragFinish {
    pub id: DragId,
    pub source: NodeId,
    pub outcome: DragOutcome,
}

struct LinkDrag {
    id: DragId,
    source: NodeId,
    url: String,
}

#[derive(Default)]
pub struct Board {
    cards: Vec<Card>,
    edges: Vec<Edge>,
    next_node: u64,
    next_drag: u64,
    drag: Option<LinkDrag>,
}

impl Board {
    /// Cards in back-to-front order.
    pub fn cards(&self) -> &[Card] {
        &self.cards
    }

    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    /// The caller supplies a prevalidated URL and world-space bounds.
    pub fn add_card(&mut self, url: String, bounds: Rect) -> Option<NodeId> {
        let id = NodeId(self.next_node);
        self.next_node = self.next_node.checked_add(1)?;
        self.cards.push(Card { id, url, bounds });
        Some(id)
    }

    /// Closing a card also removes incident edges and finishes its active drag, if any.
    #[must_use]
    pub fn remove_card(&mut self, id: NodeId) -> Option<DragFinish> {
        self.cards.retain(|card| card.id != id);
        self.edges
            .retain(|edge| edge.source != id && edge.target != id);
        let drag = self.drag.as_ref().filter(|drag| drag.source == id)?;
        self.cancel_drag(drag.id)
    }

    pub fn card_at(&self, world: Point) -> Option<NodeId> {
        topmost_at(world, self.cards.iter().map(|card| (card.id, card.bounds)))
    }

    /// Accept one link drag from a live source. The adapter has already validated the URL.
    /// Keep the returned token with the event stream so stale events cannot end another drag.
    #[must_use]
    pub fn begin_drag(&mut self, source: NodeId, url: String) -> Option<DragId> {
        if self.drag.is_some() || !self.cards.iter().any(|card| card.id == source) {
            return None;
        }
        let id = DragId(self.next_drag);
        self.next_drag = self.next_drag.checked_add(1)?;
        self.drag = Some(LinkDrag { id, source, url });
        Some(id)
    }

    #[must_use]
    pub fn cancel_drag(&mut self, id: DragId) -> Option<DragFinish> {
        let LinkDrag { id, source, .. } = self.take_drag(id)?;
        Some(DragFinish {
            id,
            source,
            outcome: DragOutcome::Cancelled,
        })
    }

    /// Only a drop on visible canvas background branches. The child uses the source's size.
    #[must_use]
    pub fn drop_drag(&mut self, id: DragId, camera: Camera, window: Point) -> Option<DragFinish> {
        let LinkDrag { id, source, url } = self.take_drag(id)?;
        let outcome = match self.drop_branch(camera, window, source, url) {
            Some(target) => DragOutcome::Dropped { target },
            None => DragOutcome::Cancelled,
        };
        Some(DragFinish {
            id,
            source,
            outcome,
        })
    }

    fn take_drag(&mut self, id: DragId) -> Option<LinkDrag> {
        if self.drag.as_ref()?.id != id {
            return None;
        }
        self.drag.take()
    }

    fn drop_branch(
        &mut self,
        camera: Camera,
        window: Point,
        source: NodeId,
        url: String,
    ) -> Option<NodeId> {
        let origin = camera.visible_world_at(window)?;
        let bounds = self.cards.iter().find(|card| card.id == source)?.bounds;
        if self.card_at(origin).is_some() {
            return None;
        }
        let target = self.add_card(url, Rect { origin, ..bounds })?;
        self.edges.push(Edge { source, target });
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE_URL: &str = "https://example.test/source";
    const TARGET_URL: &str = "https://example.test/target";
    const BACKGROUND: Point = Point::new(200.0, 200.0);

    fn setup() -> (Board, NodeId, Camera) {
        let mut board = Board::default();
        let source = board
            .add_card(
                SOURCE_URL.into(),
                Rect {
                    origin: Point::new(-100.0, 50.0),
                    width: 320.0,
                    height: 220.0,
                },
            )
            .unwrap();
        let viewport = Rect {
            origin: Point::new(40.0, 60.0),
            width: 800.0,
            height: 600.0,
        };
        let camera = Camera::new(viewport, Point::new(-120.0, 40.0), 0.5).unwrap();
        (board, source, camera)
    }

    #[test]
    fn dropping_on_background_creates_one_world_space_card_and_edge() {
        let (mut board, source, camera) = setup();
        let drag = board.begin_drag(source, TARGET_URL.into()).unwrap();
        assert_eq!(board.cards().len(), 1);
        assert!(board.edges().is_empty());

        let finish = board.drop_drag(drag, camera, BACKGROUND).unwrap();
        let DragOutcome::Dropped { target } = finish.outcome else {
            panic!("expected a successful drop");
        };
        assert_eq!((finish.id, finish.source), (drag, source));
        assert_ne!(target, source);
        assert_eq!(board.drop_drag(drag, camera, BACKGROUND), None);
        assert_eq!(board.cancel_drag(drag), None);
        assert_eq!(board.cards().len(), 2);
        assert_eq!(board.cards()[0].id, source);
        assert_eq!(board.cards()[0].url, SOURCE_URL);
        assert_eq!(board.cards()[1].id, target);
        assert_eq!(board.cards()[1].url, TARGET_URL);
        assert_eq!(board.cards()[1].bounds.origin, Point::new(200.0, 320.0));
        assert_eq!(board.edges(), &[Edge { source, target }]);

        assert_eq!(board.remove_card(source), None);
        assert_eq!(board.cards().len(), 1);
        assert_eq!(board.cards()[0].id, target);
        assert!(board.edges().is_empty());
    }

    #[test]
    fn cancelling_finishes_once_and_stale_events_cannot_end_the_next_drag() {
        let (mut board, source, camera) = setup();
        let first = board.begin_drag(source, TARGET_URL.into()).unwrap();
        assert_eq!(board.begin_drag(source, TARGET_URL.into()), None);
        assert_cancelled(board.cancel_drag(first), first, source);
        let second = board.begin_drag(source, TARGET_URL.into()).unwrap();
        assert_eq!(board.cancel_drag(first), None);
        assert_eq!(board.drop_drag(first, camera, BACKGROUND), None);
        assert_cancelled(board.cancel_drag(second), second, source);
        assert_eq!(board.cards().len(), 1);
        assert!(board.edges().is_empty());
    }

    #[test]
    fn closing_source_finishes_once_without_resurrecting_it() {
        let (mut board, source, camera) = setup();
        let drag = board.begin_drag(source, TARGET_URL.into()).unwrap();
        assert_cancelled(board.remove_card(source), drag, source);
        assert_eq!(board.drop_drag(drag, camera, BACKGROUND), None);
        assert_eq!(board.cancel_drag(drag), None);
        assert_eq!(board.begin_drag(source, TARGET_URL.into()), None);
        assert!(board.cards().is_empty());
        assert!(board.edges().is_empty());
        let next = board
            .add_card(
                TARGET_URL.into(),
                Rect {
                    origin: BACKGROUND,
                    width: 320.0,
                    height: 220.0,
                },
            )
            .unwrap();
        assert_ne!(next, source);
    }

    #[test]
    fn dropping_on_a_card_or_outside_the_canvas_cancels() {
        let (mut board, source, camera) = setup();
        for window in [
            Point::new(55.0, 70.0),
            Point::new(39.0, 200.0),
            Point::new(f64::NAN, 200.0),
        ] {
            let drag = board.begin_drag(source, TARGET_URL.into()).unwrap();
            assert_cancelled(board.drop_drag(drag, camera, window), drag, source);
            assert_eq!(board.drop_drag(drag, camera, BACKGROUND), None);
        }
        assert_eq!(board.cards().len(), 1);
        assert!(board.edges().is_empty());
    }

    fn assert_cancelled(finish: Option<DragFinish>, id: DragId, source: NodeId) {
        assert_eq!(
            finish,
            Some(DragFinish {
                id,
                source,
                outcome: DragOutcome::Cancelled,
            })
        );
    }
}
