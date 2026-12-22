//! Canvas geometry in logical units. Window positions are not camera-scaled or DPI-scaled.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn contains(self, point: Point) -> bool {
        let x = point.x - self.origin.x;
        let y = point.y - self.origin.y;
        x >= 0.0 && x < self.width && y >= 0.0 && y < self.height
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    viewport: Rect,
    world_origin: Point,
    zoom: f64,
}

impl Camera {
    /// `viewport` is in window coordinates; `world_origin` maps to its top-left.
    /// Reject invalid zoom and clamp valid zoom to the working range (10–300%).
    pub fn new(viewport: Rect, world_origin: Point, zoom: f64) -> Option<Self> {
        if !zoom.is_finite() || zoom <= 0.0 {
            return None;
        }
        Some(Self {
            viewport,
            world_origin,
            zoom: zoom.clamp(0.1, 3.0),
        })
    }

    pub fn world_to_window(self, world: Point) -> Point {
        Point::new(
            self.viewport.origin.x + (world.x - self.world_origin.x) * self.zoom,
            self.viewport.origin.y + (world.y - self.world_origin.y) * self.zoom,
        )
    }

    pub fn window_to_world(self, window: Point) -> Point {
        Point::new(
            self.world_origin.x + (window.x - self.viewport.origin.x) / self.zoom,
            self.world_origin.y + (window.y - self.viewport.origin.y) / self.zoom,
        )
    }

    /// Unscaled coordinates relative to the browser content, not the card frame.
    /// Intentionally not clipped: a drag may finish outside its source content.
    pub fn window_to_content(self, window: Point, content_origin_world: Point) -> Point {
        let world = self.window_to_world(window);
        Point::new(
            world.x - content_origin_world.x,
            world.y - content_origin_world.y,
        )
    }

    pub fn visible_world_at(self, window: Point) -> Option<Point> {
        if !self.viewport.contains(window) {
            return None;
        }
        let world = self.window_to_world(window);
        world.is_finite().then_some(world)
    }
}

/// Hit-test visible bounds supplied in back-to-front paint order.
pub fn topmost_at<T>(
    point: Point,
    mut visible: impl DoubleEndedIterator<Item = (T, Rect)>,
) -> Option<T> {
    visible
        .rfind(|(_, bounds)| bounds.contains(point))
        .map(|(object, _)| object)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            origin: Point::new(x, y),
            width,
            height,
        }
    }

    #[test]
    fn window_world_and_content_offsets_at_both_zooms() {
        let viewport = rect(40.0, 60.0, 800.0, 600.0);
        let world_origin = Point::new(-200.0, 100.0);
        // The card starts at (-160, 120), with a 10 by 30 content inset.
        let content_origin = Point::new(-150.0, 150.0);
        let world = Point::new(-130.0, 160.0);
        for (zoom, window) in [
            (0.5, Point::new(75.0, 90.0)),
            (1.0, Point::new(110.0, 120.0)),
        ] {
            let camera = Camera::new(viewport, world_origin, zoom).unwrap();
            assert_eq!(camera.world_to_window(world), window);
            assert_eq!(camera.window_to_world(window), world);
            assert_eq!(
                camera.window_to_content(window, content_origin),
                Point::new(20.0, 10.0)
            );
        }
    }

    #[test]
    fn frontmost_visible_bounds_win() {
        let objects = [
            ("back", true, rect(-10.0, -10.0, 50.0, 50.0)),
            ("front", true, rect(0.0, 0.0, 10.0, 10.0)),
            ("hidden", false, rect(0.0, 0.0, 20.0, 20.0)),
        ];
        let visible = || {
            objects
                .into_iter()
                .filter(|&(_, visible, _)| visible)
                .map(|(id, _, bounds)| (id, bounds))
        };
        assert_eq!(topmost_at(Point::new(5.0, 5.0), visible()), Some("front"));
        assert_eq!(topmost_at(Point::new(10.0, 5.0), visible()), Some("back"));
        assert_eq!(topmost_at(Point::new(50.0, 50.0), visible()), None);
    }

    #[test]
    fn invalid_zoom_is_rejected_and_finite_positive_zoom_is_bounded() {
        let viewport = rect(0.0, 0.0, 800.0, 600.0);
        let origin = Point::new(0.0, 0.0);
        for invalid in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(Camera::new(viewport, origin, invalid).is_none());
        }
        let world = Point::new(10.0, 10.0);
        for (zoom, expected) in [(f64::MIN_POSITIVE, 1.0), (f64::MAX, 30.0)] {
            let camera = Camera::new(viewport, origin, zoom).unwrap();
            assert_eq!(
                camera.world_to_window(world),
                Point::new(expected, expected)
            );
        }
    }
}
