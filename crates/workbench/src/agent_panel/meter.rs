//! The meter under the message box: how full the agent's context window is, and what
//! the session has cost, as the agent reports them (ACP's `usage_update`).

use acp::types::Cost;
use gpui::SharedString;

/// Above this share of the window the meter stands out.
const NEARLY_FULL: u64 = 80;

/// Made once per report, not per frame.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Meter {
    pub label: SharedString,
    pub details: SharedString,
    pub nearly_full: bool,
    /// The cost, if it is in dollars.
    pub dollars: Option<f64>,
}

impl Meter {
    /// `None` for numbers that make no sense (they come from the agent).
    pub(super) fn new(used: u64, size: u64, cost: Option<&Cost>) -> Option<Self> {
        if size == 0 {
            return None;
        }
        // At most 999%: a wrong report must not stretch the panel.
        let percent = (u128::from(used) * 100 / u128::from(size)).min(999) as u64;
        let mut label = format!("{percent}% context");
        let mut details = format!(
            "{} of {} tokens of the model's context window are in use.",
            tokens(used),
            tokens(size)
        );
        if let Some(amount) = cost.and_then(money) {
            label.push_str(&format!(" · {amount}"));
            details.push_str(&format!("\nThis conversation has cost {amount} so far."));
        }
        Some(Self {
            label: label.into(),
            details: details.into(),
            nearly_full: percent >= NEARLY_FULL,
            dollars: (cost.filter(|c| c.currency == "USD" && (0.0..1e9).contains(&c.amount)))
                .map(|c| c.amount),
        })
    }
}

/// "850", "53K", "1.2M".
fn tokens(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..999_500 => format!("{:.0}K", n as f64 / 1e3),
        _ => {
            let millions = format!("{:.1}", n as f64 / 1e6);
            format!("{}M", millions.trim_end_matches(".0"))
        }
    }
}

/// "$0.045", "$12.30", "3.10 EUR".
fn money(cost: &Cost) -> Option<String> {
    let currency = cost.currency.as_str();
    let valid = (0.0..1e9).contains(&cost.amount)
        && currency.len() == 3
        && currency.bytes().all(|b| b.is_ascii_uppercase());
    if !valid {
        return None;
    }
    // Small amounts need more digits to say anything.
    let digits = if cost.amount < 1.0 { 3 } else { 2 };
    let amount = format!("{:.digits$}", cost.amount);
    Some(match currency {
        "USD" => format!("${amount}"),
        _ => format!("{amount} {currency}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cost(amount: f64, currency: &str) -> Cost {
        Cost {
            amount,
            currency: currency.into(),
        }
    }

    #[test]
    fn reports_are_shown_in_a_few_words() {
        let meter = Meter::new(53_000, 200_000, Some(&cost(0.0451, "USD"))).unwrap();
        assert_eq!(meter.label, "26% context · $0.045");
        assert!(meter.details.contains("53K of 200K"));
        assert!(!meter.nearly_full);
        let meter = Meter::new(900_000, 1_000_000, None).unwrap();
        assert_eq!(meter.label, "90% context");
        assert!(meter.nearly_full && meter.details.contains("of 1M"));
        assert_eq!(tokens(1_250_000), "1.2M");
        assert_eq!(money(&cost(12.3, "EUR")).as_deref(), Some("12.30 EUR"));
    }

    #[test]
    fn nonsense_from_an_agent_is_not_shown() {
        assert_eq!(Meter::new(5, 0, None), None);
        assert_eq!(Meter::new(u64::MAX, 1, None).unwrap().label, "999% context");
        for bad in [
            cost(f64::NAN, "USD"),
            cost(f64::INFINITY, "USD"),
            cost(-1.0, "USD"),
            cost(1.0, "\u{202E}US"),
            cost(1.0, "dollars"),
        ] {
            assert_eq!(Meter::new(1, 100, Some(&bad)).unwrap().label, "1% context");
        }
    }
}
