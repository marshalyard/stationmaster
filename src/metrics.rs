//! Counts of what has happened, served in the Prometheus text format.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use telegraph::metrics::Text;

use crate::model::Kind;

/// Requests, by the status answered.
#[derive(Default)]
pub struct Metrics(Mutex<BTreeMap<u16, u64>>);

impl Metrics {
    pub fn answered(&self, status: u16) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *all.entry(status).or_default() += 1;
    }

    /// `spans` is how many were sent and dropped, when tracing is on.
    pub fn render(
        &self,
        things: &[(Kind, usize)],
        revision: i64,
        spans: Option<(u64, u64)>,
    ) -> String {
        let mut text = Text::default();
        let name = "stationmaster_requests_total";
        text.head(name, "counter", "Requests, by the status answered.");
        for (status, count) in self.0.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            text.sample(name, &format!("status=\"{status}\""), count);
        }
        let name = "stationmaster_things";
        text.head(name, "gauge", "What is stored, by kind.");
        for (kind, count) in things {
            text.sample(name, &format!("kind=\"{}\"", kind.as_str()), count);
        }
        let name = "stationmaster_revision";
        text.head(name, "gauge", "The number of the last change.");
        text.sample(name, "", revision);
        if let Some((exported, dropped)) = spans {
            let name = "stationmaster_spans_total";
            let help =
                "Spans of sampled traces, by whether they reached the collector or were dropped.";
            text.head(name, "counter", help);
            text.sample(name, "result=\"exported\"", exported);
            text.sample(name, "result=\"dropped\"", dropped);
        }
        text.finish()
    }
}
