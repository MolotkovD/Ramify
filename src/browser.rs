//! Browser instance identities and the local fixture policy are independent of CEF.

use ramify::domain::NodeId;
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Instance {
    node: NodeId,
    generation: u64,
}

/// One offer per owned pointer gesture, in one browser generation's mailbox.
/// Reading the offer does not consume our obligation to end the CEF drag.
#[derive(Default)]
pub(crate) enum DragGate<T> {
    #[default]
    Idle,
    Armed,
    Accepted {
        offer: Option<String>,
        operation: T,
    },
}

impl<T> DragGate<T> {
    pub fn arm(&mut self) {
        if matches!(self, Self::Idle) {
            *self = Self::Armed;
        }
    }

    pub fn accept(&mut self, url: String, operation: T) -> bool {
        if !matches!(self, Self::Armed) {
            return false;
        }
        *self = Self::Accepted {
            offer: Some(url),
            operation,
        };
        true
    }

    pub fn take_offer(&mut self) -> Option<String> {
        match self {
            Self::Accepted { offer, .. } => offer.take(),
            _ => None,
        }
    }

    pub fn finish(&mut self) -> Option<T> {
        match std::mem::take(self) {
            Self::Accepted { operation, .. } => Some(operation),
            _ => None,
        }
    }
}

pub(crate) struct Registry<T> {
    next_generation: u64,
    slots: HashMap<NodeId, (Instance, T)>,
}

impl<T> Default for Registry<T> {
    fn default() -> Self {
        Self {
            next_generation: 0,
            slots: HashMap::new(),
        }
    }
}

impl<T> Registry<T> {
    pub fn insert(
        &mut self,
        node: NodeId,
        create: impl FnOnce() -> Result<T, &'static str>,
    ) -> Result<Instance, &'static str> {
        let Entry::Vacant(slot) = self.slots.entry(node) else {
            return Err("node already has a browser");
        };
        let id = Instance {
            node,
            generation: self.next_generation,
        };
        self.next_generation = self
            .next_generation
            .checked_add(1)
            .ok_or("browser generation exhausted")?;
        slot.insert((id, create()?));
        Ok(id)
    }

    pub fn get(&self, id: Instance) -> Option<&T> {
        let (current, value) = self.slots.get(&id.node)?;
        (*current == id).then_some(value)
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.slots.values().map(|(_, value)| value)
    }

    pub fn reap(&mut self, closed: impl Fn(&T) -> bool) {
        self.slots.retain(|_, (_, value)| !closed(value));
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Fixture {
    port: u16,
}

impl Fixture {
    pub fn from_env() -> Result<Self, String> {
        let port = match std::env::var("RAMIFY_FIXTURE_PORT") {
            Ok(value) => value
                .parse::<u16>()
                .ok()
                .filter(|&port| port != 0)
                .ok_or("RAMIFY_FIXTURE_PORT must be a nonzero TCP port")?,
            Err(std::env::VarError::NotPresent) => 8000,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err("RAMIFY_FIXTURE_PORT must be a nonzero TCP port".into());
            }
        };
        Ok(Self { port })
    }

    pub fn start_url(self) -> String {
        format!("http://{}/", self.authority("127.0.0.1"))
    }

    fn authority(self, host: &str) -> String {
        if self.port == 80 {
            host.to_owned()
        } else {
            format!("{host}:{}", self.port)
        }
    }

    /// Only canonical HTTP URLs from CEF, or our own generated start URL.
    /// Match the entire authority, not a prefix or any portion of a path.
    pub fn allows(self, url: &str) -> bool {
        let Some((authority, _)) = url
            .strip_prefix("http://")
            .and_then(|url| url.split_once('/'))
        else {
            return false;
        };
        authority == self.authority("127.0.0.1") || authority == self.authority("localhost")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ramify::{
        canvas::{Point, Rect},
        domain::Board,
    };

    #[test]
    fn offer_is_one_shot_but_must_still_finish_once() {
        let mut drag = DragGate::default();
        assert!(!drag.accept("late".into(), 1));
        drag.arm();
        assert!(drag.accept("link".into(), 2));
        assert_eq!(drag.take_offer().as_deref(), Some("link"));
        assert_eq!(drag.take_offer(), None);
        assert!(!drag.accept("duplicate".into(), 3));
        assert_eq!(drag.finish(), Some(2));
        assert_eq!(drag.finish(), None);
        assert!(!drag.accept("late".into(), 4));
        drag.arm();
        assert_eq!(drag.finish(), None);
    }

    #[test]
    fn replacement_and_second_node_have_distinct_lifetimes() {
        let mut board = Board::default();
        let rect = Rect {
            origin: Point::new(0., 0.),
            width: 640.,
            height: 480.,
        };
        let node = board.add_card(String::new(), rect).unwrap();
        let second = board.add_card(String::new(), rect).unwrap();
        let mut registry = Registry::default();
        let old = registry.insert(node, || Ok(1)).unwrap();
        assert!(
            registry
                .insert(node, || panic!("duplicate creation"))
                .is_err()
        );
        let other = registry.insert(second, || Ok(3)).unwrap();
        registry.reap(|value| *value == 1);
        let replacement = registry.insert(node, || Ok(4)).unwrap();
        assert_eq!(registry.get(old), None);
        assert_eq!(registry.get(replacement), Some(&4));
        assert_eq!(registry.get(other), Some(&3));
    }

    #[test]
    fn fixture_allows_only_the_two_http_authorities_at_its_port() {
        let fixture = Fixture { port: 8000 };
        for allowed in [fixture.start_url().as_str(), "http://localhost:8000/a?b#c"] {
            assert!(fixture.allows(allowed), "{allowed}");
        }
        for denied in [
            "https://127.0.0.1:8000/",
            "http://127.0.0.1:8001/",
            "http://localhost:8000@other.invalid/",
            "http://user@localhost:8000/",
            "http://localhost.other.invalid:8000/",
            "http://[::1]:8000/",
            "http://127.0.0.1:8000\\@other.invalid/",
            "file:///localhost:8000/",
        ] {
            assert!(!fixture.allows(denied), "{denied}");
        }
        assert!(Fixture { port: 80 }.allows("http://localhost/"));
    }
}
