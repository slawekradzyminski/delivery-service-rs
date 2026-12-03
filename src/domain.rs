//! The delivery state machine, free of I/O.
//!
//! ```text
//! BOOKED ──shipped──▶ PACKED ─▶ IN_TRANSIT ─▶ OUT_FOR_DELIVERY ─┬─▶ DELIVERED
//!   │                                              ▲             └─▶ FAILED_ATTEMPT
//!   └─cancelled─▶ CANCELLED                        └──(attempts < max)──┘   │
//!                                                     (attempts = max) ▼
//!                                                     RETURNING ─▶ RETURNED
//! ```
//!
//! Courier steps move `PACKED` … `RETURNING`; shop events (`order.paid`, `shipment.shipped`,
//! `order.cancelled`, `shipment.delivered`) move the rest.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use siphasher::sip::SipHasher13;
use std::hash::{Hash, Hasher};

use crate::bugs::Bug;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Status {
    Booked,
    Packed,
    InTransit,
    OutForDelivery,
    FailedAttempt,
    Returning,
    Delivered,
    Returned,
    Cancelled,
}

impl Status {
    pub const ALL: [Status; 9] = [
        Status::Booked,
        Status::Packed,
        Status::InTransit,
        Status::OutForDelivery,
        Status::FailedAttempt,
        Status::Returning,
        Status::Delivered,
        Status::Returned,
        Status::Cancelled,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Booked => "BOOKED",
            Status::Packed => "PACKED",
            Status::InTransit => "IN_TRANSIT",
            Status::OutForDelivery => "OUT_FOR_DELIVERY",
            Status::FailedAttempt => "FAILED_ATTEMPT",
            Status::Returning => "RETURNING",
            Status::Delivered => "DELIVERED",
            Status::Returned => "RETURNED",
            Status::Cancelled => "CANCELLED",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Status> {
        Status::ALL.into_iter().find(|s| s.as_str() == text)
    }

    /// No further change, by courier or shop (except the discrepancy flag).
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Status::Delivered | Status::Returned | Status::Cancelled
        )
    }

    /// The courier moves it: handed over and not finished.
    #[must_use]
    pub fn is_moving(self) -> bool {
        !self.is_terminal() && self != Status::Booked
    }
}

/// Outcome of one doorstep attempt, as scripted by a tester.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Attempt {
    Deliver,
    Fail,
}

impl Attempt {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Attempt::Deliver => "DELIVER",
            Attempt::Fail => "FAIL",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Attempt> {
        match text {
            "DELIVER" => Some(Attempt::Deliver),
            "FAIL" => Some(Attempt::Fail),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Actor {
    Courier,
    Shop,
    Tester,
}

impl Actor {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Actor::Courier => "courier",
            Actor::Shop => "shop",
            Actor::Tester => "tester",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    pub city: Option<String>,
    pub zip_code: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub id: i64,
    pub order_id: i64,
    pub username: String,
    pub tracking_code: String,
    pub status: Status,
    pub attempts: i32,
    pub max_attempts: i32,
    pub destination: Option<Destination>,
    pub paused: bool,
    pub script: Vec<Attempt>,
    pub discrepancy: bool,
    pub next_step_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// One change to a delivery, with the timeline entry it writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub to: Status,
    pub attempts: i32,
    pub script: Vec<Attempt>,
    pub discrepancy: bool,
    pub location: String,
    pub description: String,
}

/// Deterministic outcome of doorstep attempt `attempt` (1-based) of the order's delivery:
/// the same order, attempt and seed always give the same answer.
#[must_use]
pub fn attempt_fails(order_id: i64, attempt: i32, seed: &str, failure_rate: f64) -> bool {
    if failure_rate <= 0.0 {
        return false;
    }
    if failure_rate >= 1.0 {
        return true;
    }
    let mut hasher = SipHasher13::new_with_keys(0x6177_6573_6f6d_6500, 0x6465_6c69_7665_7279);
    seed.hash(&mut hasher);
    order_id.hash(&mut hasher);
    attempt.hash(&mut hasher);
    #[allow(clippy::cast_precision_loss)]
    let unit = hasher.finish() as f64 / u64::MAX as f64;
    unit < failure_rate
}

fn city(delivery: &Delivery) -> String {
    delivery
        .destination
        .as_ref()
        .and_then(|d| d.city.clone())
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| "Local depot".to_owned())
}

fn transition(
    delivery: &Delivery,
    to: Status,
    location: String,
    description: String,
) -> Transition {
    Transition {
        to,
        attempts: delivery.attempts,
        script: delivery.script.clone(),
        discrepancy: delivery.discrepancy,
        location,
        description,
    }
}

/// The text of the first timeline entry.
#[must_use]
pub fn booked_entry() -> (String, String) {
    (
        "Awesome Express".to_owned(),
        "Delivery booked; waiting for the warehouse to hand over the parcel".to_owned(),
    )
}

/// One courier step, or `None` when the delivery is not moving. `fails(attempt)` decides an
/// unscripted doorstep attempt; a scripted one takes the script's next entry.
pub fn courier_step(delivery: &Delivery, fails: impl FnOnce(i32) -> bool) -> Option<Transition> {
    let here = city(delivery);
    // Bug mode B45.
    let retry = if crate::bugs::on(Bug::B45) {
        delivery.attempts <= delivery.max_attempts
    } else {
        delivery.attempts < delivery.max_attempts
    };
    let step = match delivery.status {
        // Bug mode B46.
        Status::Packed if crate::bugs::on(Bug::B46) => transition(
            delivery,
            Status::OutForDelivery,
            here,
            format!(
                "Out for delivery (attempt {} of {})",
                delivery.attempts + 1,
                delivery.max_attempts
            ),
        ),
        Status::Packed => transition(
            delivery,
            Status::InTransit,
            "Central sorting hub".into(),
            "Parcel sorted and in transit".into(),
        ),
        Status::InTransit => transition(
            delivery,
            Status::OutForDelivery,
            here,
            format!(
                "Out for delivery (attempt {} of {})",
                delivery.attempts + 1,
                delivery.max_attempts
            ),
        ),
        Status::OutForDelivery => {
            let attempt = delivery.attempts + 1;
            let mut script = delivery.script.clone();
            let failed = if script.is_empty() {
                fails(attempt)
            } else {
                script.remove(0) == Attempt::Fail
            };
            let mut next = if failed {
                transition(
                    delivery,
                    Status::FailedAttempt,
                    here,
                    format!("Delivery attempt {attempt} failed: nobody at the address"),
                )
            } else {
                transition(delivery, Status::Delivered, here, "Delivered".into())
            };
            next.attempts = attempt;
            next.script = script;
            next
        }
        Status::FailedAttempt if retry => transition(
            delivery,
            Status::OutForDelivery,
            here,
            format!(
                "Out for delivery again (attempt {} of {})",
                delivery.attempts + 1,
                delivery.max_attempts
            ),
        ),
        Status::FailedAttempt => transition(
            delivery,
            Status::Returning,
            "Central sorting hub".into(),
            format!(
                "Returning to the sender after {} failed attempt(s)",
                delivery.attempts
            ),
        ),
        Status::Returning => transition(
            delivery,
            Status::Returned,
            "Warehouse dock".into(),
            "Parcel returned to the sender".into(),
        ),
        _ => return None,
    };
    Some(step)
}

/// `shipment.shipped`: the warehouse hands the parcel over.
#[must_use]
pub fn on_shipped(delivery: &Delivery) -> Option<Transition> {
    (delivery.status == Status::Booked).then(|| {
        transition(
            delivery,
            Status::Packed,
            "Warehouse dock".into(),
            "Parcel packed and handed over to the courier".into(),
        )
    })
}

/// `order.cancelled`: only a delivery that is not handed over yet can be cancelled.
#[must_use]
pub fn on_cancelled(delivery: &Delivery, reason: Option<&str>) -> Option<Transition> {
    (delivery.status == Status::Booked).then(|| {
        let reason = reason.map_or_else(String::new, |r| format!(" ({r})"));
        transition(
            delivery,
            Status::Cancelled,
            "Awesome Express".into(),
            format!("Delivery cancelled: the order was cancelled{reason}"),
        )
    })
}

/// `shipment.delivered`: the shop says the parcel arrived. An open delivery closes as
/// delivered; one already going back is kept and flagged, so the disagreement stays visible.
#[must_use]
pub fn on_shop_delivered(delivery: &Delivery) -> Option<Transition> {
    match delivery.status {
        Status::Delivered | Status::Cancelled => None,
        Status::Returning | Status::Returned if delivery.discrepancy => None,
        Status::Returning | Status::Returned => {
            let mut flagged = transition(
                delivery,
                delivery.status,
                "Awesome Express".into(),
                "The shop reports this parcel as delivered, but the courier is returning it".into(),
            );
            flagged.discrepancy = true;
            Some(flagged)
        }
        _ => Some(transition(
            delivery,
            Status::Delivered,
            city(delivery),
            "Confirmed delivered by the shop".into(),
        )),
    }
}

/// Steps left until `DELIVERED` on the happy path, for the estimate; `None` when not heading
/// there, including a failed last attempt (the next step is `RETURNING`).
#[must_use]
pub fn steps_to_delivery(delivery: &Delivery) -> Option<i32> {
    match delivery.status {
        Status::Packed => Some(3),
        Status::InTransit => Some(2),
        Status::FailedAttempt if delivery.attempts < delivery.max_attempts => Some(2),
        Status::OutForDelivery => Some(1),
        _ => None,
    }
}

/// A tracking code: `AWX` and ten digits.
#[must_use]
pub fn tracking_code(random: u64) -> String {
    format!("AWX{:010}", random % 10_000_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn delivery(status: Status) -> Delivery {
        let at = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
        Delivery {
            id: 1,
            order_id: 17,
            username: "client".into(),
            tracking_code: "AWX0000000017".into(),
            status,
            attempts: 0,
            max_attempts: 2,
            destination: Some(Destination {
                city: Some("Kraków".into()),
                zip_code: None,
                country: None,
            }),
            paused: false,
            script: vec![],
            discrepancy: false,
            next_step_at: None,
            created_at: at,
            updated_at: at,
        }
    }

    #[test]
    fn statuses_round_trip_and_classify() {
        for status in Status::ALL {
            assert_eq!(Status::parse(status.as_str()), Some(status));
        }
        assert_eq!(Status::parse("LOST"), None);
        let moving: Vec<_> = Status::ALL.into_iter().filter(|s| s.is_moving()).collect();
        assert_eq!(
            moving,
            [
                Status::Packed,
                Status::InTransit,
                Status::OutForDelivery,
                Status::FailedAttempt,
                Status::Returning
            ]
        );
    }

    #[test]
    fn the_happy_path_takes_three_courier_steps() {
        let mut d = delivery(Status::Packed);
        for expected in [Status::InTransit, Status::OutForDelivery, Status::Delivered] {
            let t = courier_step(&d, |_| false).unwrap();
            assert_eq!(t.to, expected);
            d.status = t.to;
            d.attempts = t.attempts;
        }
        assert_eq!(d.attempts, 1);
        assert!(courier_step(&d, |_| false).is_none());
    }

    #[test]
    fn failed_attempts_retry_then_return() {
        let mut d = delivery(Status::OutForDelivery);
        let mut seen = vec![];
        while let Some(t) = courier_step(&d, |_| true) {
            seen.push(t.to);
            d.status = t.to;
            d.attempts = t.attempts;
        }
        assert_eq!(
            seen,
            [
                Status::FailedAttempt,
                Status::OutForDelivery,
                Status::FailedAttempt,
                Status::Returning,
                Status::Returned
            ]
        );
        assert_eq!(d.attempts, 2);
    }

    #[test]
    fn bug_mode_b45() {
        let mut d = delivery(Status::FailedAttempt);
        d.attempts = 2;
        let t = crate::bugs::with_mode(true, || courier_step(&d, |_| true)).unwrap();
        assert_eq!(t.to, Status::OutForDelivery);
        assert_eq!(t.description, "Out for delivery again (attempt 3 of 2)");
        d.attempts = 1;
        let t = crate::bugs::with_mode(true, || courier_step(&d, |_| true)).unwrap();
        assert_eq!(t.description, "Out for delivery again (attempt 2 of 2)");
    }

    #[test]
    fn bug_mode_b46() {
        let t = crate::bugs::with_mode(true, || courier_step(&delivery(Status::Packed), |_| false))
            .unwrap();
        assert_eq!(t.to, Status::OutForDelivery);
        assert_eq!(t.location, "Kraków");
        assert_eq!(t.description, "Out for delivery (attempt 1 of 2)");
        let t =
            crate::bugs::with_mode(false, || courier_step(&delivery(Status::Packed), |_| false))
                .unwrap();
        assert_eq!(t.to, Status::InTransit);
    }

    #[test]
    fn a_script_wins_over_the_random_outcome_and_is_consumed() {
        let mut d = delivery(Status::OutForDelivery);
        d.script = vec![Attempt::Fail, Attempt::Deliver];
        let t = courier_step(&d, |_| panic!("scripted attempts are not random")).unwrap();
        assert_eq!((t.to, t.attempts), (Status::FailedAttempt, 1));
        assert_eq!(t.script, vec![Attempt::Deliver]);
        assert_eq!(
            t.description,
            "Delivery attempt 1 failed: nobody at the address"
        );
        assert_eq!(t.location, "Kraków");
    }

    #[test]
    fn booked_and_finished_deliveries_do_not_move() {
        for status in [
            Status::Booked,
            Status::Delivered,
            Status::Returned,
            Status::Cancelled,
        ] {
            assert!(
                courier_step(&delivery(status), |_| false).is_none(),
                "{status:?}"
            );
        }
    }

    #[test]
    fn shop_events_follow_the_rules() {
        assert_eq!(
            on_shipped(&delivery(Status::Booked)).unwrap().to,
            Status::Packed
        );
        assert!(on_shipped(&delivery(Status::InTransit)).is_none());

        let cancelled = on_cancelled(&delivery(Status::Booked), Some("CUSTOMER")).unwrap();
        assert_eq!(cancelled.to, Status::Cancelled);
        assert!(cancelled.description.ends_with("(CUSTOMER)"));
        assert!(on_cancelled(&delivery(Status::Packed), None).is_none());

        let closed = on_shop_delivered(&delivery(Status::OutForDelivery)).unwrap();
        assert_eq!((closed.to, closed.discrepancy), (Status::Delivered, false));
        assert!(on_shop_delivered(&delivery(Status::Delivered)).is_none());
        assert!(on_shop_delivered(&delivery(Status::Cancelled)).is_none());

        let flagged = on_shop_delivered(&delivery(Status::Returned)).unwrap();
        assert_eq!((flagged.to, flagged.discrepancy), (Status::Returned, true));
        let mut already = delivery(Status::Returned);
        already.discrepancy = true;
        assert!(on_shop_delivered(&already).is_none());
    }

    #[test]
    fn outcomes_are_deterministic_and_follow_the_rate() {
        assert_eq!(
            attempt_fails(17, 1, "s", 0.5),
            attempt_fails(17, 1, "s", 0.5)
        );
        assert!(!attempt_fails(17, 1, "s", 0.0));
        assert!(attempt_fails(17, 1, "s", 1.0));
        let failures = (0..10_000)
            .filter(|id| attempt_fails(*id, 1, "awesome", 0.2))
            .count();
        assert!((1_700..2_300).contains(&failures), "{failures}");
        let other_seed = (0..1_000)
            .filter(|id| attempt_fails(*id, 1, "a", 0.5) != attempt_fails(*id, 1, "b", 0.5))
            .count();
        assert!(other_seed > 300, "the seed changes the outcomes");
    }

    #[test]
    fn only_a_delivery_heading_for_the_door_has_steps_left() {
        assert_eq!(steps_to_delivery(&delivery(Status::Packed)), Some(3));
        assert_eq!(steps_to_delivery(&delivery(Status::InTransit)), Some(2));
        assert_eq!(
            steps_to_delivery(&delivery(Status::OutForDelivery)),
            Some(1)
        );
        for status in [
            Status::Booked,
            Status::Returning,
            Status::Delivered,
            Status::Returned,
            Status::Cancelled,
        ] {
            assert_eq!(steps_to_delivery(&delivery(status)), None, "{status:?}");
        }
    }

    #[test]
    fn a_failed_attempt_has_steps_left_only_while_attempts_remain() {
        let mut d = delivery(Status::FailedAttempt);
        d.attempts = 1;
        assert_eq!(steps_to_delivery(&d), Some(2), "attempt 1 of 2 failed");
        d.attempts = 2;
        assert_eq!(steps_to_delivery(&d), None, "attempt 2 of 2 failed");
        assert_eq!(courier_step(&d, |_| false).unwrap().to, Status::Returning);
    }

    #[test]
    fn tracking_codes_have_a_fixed_shape() {
        assert_eq!(tracking_code(42), "AWX0000000042");
        assert_eq!(tracking_code(u64::MAX).len(), 13);
    }

    #[test]
    fn an_unknown_city_falls_back_to_the_depot() {
        let mut d = delivery(Status::InTransit);
        d.destination = None;
        assert_eq!(courier_step(&d, |_| false).unwrap().location, "Local depot");
    }
}
