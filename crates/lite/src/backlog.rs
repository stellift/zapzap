use std::time::{Duration, Instant};
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Node, NodeRef};

const BATCH: u32 = 200;
const REST: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct Backlog {
    left: u32,
    asked: bool,
    next: Option<Instant>,
}

impl Backlog {
    pub fn handle(&mut self, node: &NodeRef<'_>, now: Instant) {
        if node.tag == "ib" {
            if let Some(preview) = node.get_optional_child("offline_preview") {
                let count = preview.get_attr("count").map(|count| count.as_str());
                self.left = count.and_then(|count| count.parse().ok()).unwrap_or(0);
                self.asked = false;
                self.next = (self.left > 0).then_some(now);
            } else if node.get_optional_child("offline").is_some() {
                *self = Backlog::default();
            }
        } else if node.get_attr("offline").is_some() {
            self.left = self.left.saturating_sub(1);
            if self.left == 0 {
                *self = Backlog::default();
            } else if std::mem::take(&mut self.asked) {
                self.next = Some(now + REST);
            }
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    pub fn step(&mut self, now: Instant) -> Option<Node> {
        self.next.take_if(|next| *next <= now)?;
        self.asked = true;
        let batch = NodeBuilder::new("offline_batch")
            .attr("count", BATCH.to_string())
            .build();
        Some(NodeBuilder::new("ib").children([batch]).build())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::tests::{node, value};

    fn preview(count: &str) -> Node {
        let preview = node("offline_preview", &[("count", count)], vec![]);
        node("ib", &[], vec![preview])
    }

    #[test]
    fn a_long_backlog_is_asked_for_until_it_ends() {
        let mut backlog = Backlog::default();
        let mut now = Instant::now();
        let kept = node("message", &[("offline", "1")], vec![]);
        backlog.handle(&preview("1000").as_node_ref(), now);
        let (mut asked, mut arrived) = (0, 0);
        while arrived < 1000 {
            let node = backlog.step(now).expect("the server is left waiting");
            let batch = node.get_optional_child("offline_batch").unwrap();
            assert_eq!(value(batch, "count").as_deref(), Some("200"));
            assert!(backlog.step(now).is_none());
            asked += 1;
            for _ in 0..200 {
                backlog.handle(&kept.as_node_ref(), now);
            }
            arrived += 200;
            assert!(backlog.step(now).is_none());
            now += REST;
        }
        assert_eq!(asked, 5);
        assert_eq!(backlog.deadline(), None);
    }

    #[test]
    fn nothing_is_asked_without_a_backlog_or_after_its_end() {
        let mut backlog = Backlog::default();
        let now = Instant::now();
        backlog.handle(&preview("0").as_node_ref(), now);
        assert!(backlog.step(now).is_none());
        let fresh = node("message", &[], vec![]);
        backlog.handle(&preview("300").as_node_ref(), now);
        assert!(backlog.step(now).is_some());
        backlog.handle(&fresh.as_node_ref(), now);
        assert_eq!(backlog.deadline(), None);
        let kept = node("receipt", &[("offline", "0")], vec![]);
        backlog.handle(&kept.as_node_ref(), now);
        assert!(backlog.deadline().is_some());
        let end = node("offline", &[("count", "300")], vec![]);
        backlog.handle(&node("ib", &[], vec![end]).as_node_ref(), now);
        assert_eq!(backlog.deadline(), None);
    }
}
