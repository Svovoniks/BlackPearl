#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{open_settings, read};

// Match the existing desktop's PhoneFirewall policy for the phone listener.
// This describes the firewall decision only. It cannot prove reachability.
const DOMAIN: i32 = 1;
const PRIVATE: i32 = 2;
const PUBLIC: i32 = 4;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    #[default]
    Unknown,
    Allowed,
    Off,
    Blocked,
    Undecided,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    pub verdict: Verdict,
    pub profile: i32,
    pub network: Option<String>,
    pub others: Vec<String>,
}

#[cfg(windows)]
impl Status {
    pub(crate) fn record(&self, port: u16) {
        crate::diagnostics::record(
            "phone.firewall",
            &[
                ("verdict", self.verdict as i64),
                ("profile", i64::from(self.profile)),
                ("port", i64::from(port)),
            ],
        );
    }
}

fn port_matches(ports: &str, port: u16, specific_program: bool) -> bool {
    if matches!(ports.trim(), "" | "*") {
        return specific_program;
    }
    ports.split(',').any(|part| match part.split_once('-') {
        Some((a, b)) => {
            a.trim().parse::<u16>().is_ok_and(|a| a <= port)
                && b.trim().parse::<u16>().is_ok_and(|b| port <= b)
        }
        None => part.trim().parse::<u16>() == Ok(port),
    })
}

#[derive(Default)]
struct Rules {
    pub allowed: i32,
    pub blocked: i32,
}

impl Rules {
    fn verdict(
        &self,
        profile: i32,
        enabled: bool,
        block_all: bool,
        default_allow: bool,
        quiet: bool,
    ) -> Verdict {
        if !enabled {
            Verdict::Off
        } else if block_all || self.blocked & profile != 0 {
            Verdict::Blocked
        } else if self.allowed & profile != 0 {
            Verdict::Allowed
        } else if default_allow {
            Verdict::Off
        } else if quiet {
            Verdict::Blocked
        } else {
            Verdict::Undecided
        }
    }
}

fn combined(decisions: &[Verdict]) -> Verdict {
    [
        Verdict::Blocked,
        Verdict::Undecided,
        Verdict::Unknown,
        Verdict::Allowed,
        Verdict::Off,
    ]
    .into_iter()
    .find(|v| decisions.contains(v))
    .unwrap_or_default()
}

pub(crate) fn description(status: Option<&Status>) -> (String, bool) {
    let Some(status) = status else {
        return ("Checking Windows Firewall.".into(), false);
    };
    let network = status
        .network
        .as_deref()
        .filter(|n| !n.is_empty())
        .unwrap_or("this network");
    let mut message = match status.verdict {
        Verdict::Allowed => format!("Windows Firewall lets BlackPearl in on {network}."),
        Verdict::Off => format!("Windows Firewall is off or allows inbound traffic by default on {network}."),
        Verdict::Undecided => "Windows Firewall is waiting for permission. To allow BlackPearl on your home network, open Firewall settings and select BlackPearl for your network profile.".into(),
        Verdict::Blocked => {
            let mut message = format!("Windows Firewall blocks BlackPearl on {network}. Phones there need the room server.");
            message.push_str(match status.profile {
                PUBLIC => " Windows classifies this network as public. If it's your trusted home network, check its profile under Windows Settings › Network & internet before selecting BlackPearl in Firewall settings.",
                DOMAIN => " Check the domain policy with your administrator.",
                PRIVATE => " To allow it, open Firewall settings, choose Change settings and select BlackPearl for private networks.",
                _ => " Check BlackPearl's network permissions in Firewall settings.",
            });
            message
        }
        Verdict::Unknown => "BlackPearl can't tell whether Windows Firewall lets phones in.".into(),
    };
    if !status.others.is_empty() {
        message.push_str(&format!(
            " Also check firewall settings in {}.",
            status.others.join(" and ")
        ));
    }
    (
        message,
        matches!(status.verdict, Verdict::Blocked | Verdict::Undecided),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_rules_and_respects_block_precedence() {
        for ports in ["", "*", "  "] {
            assert!(port_matches(ports, 47831, true));
            assert!(!port_matches(ports, 47831, false));
        }
        assert!(port_matches("2, 47830-47839", 47831, false));
        assert!(!port_matches("47830,47832-47840", 47831, true));
        let rules = Rules {
            allowed: PUBLIC | PRIVATE,
            blocked: PUBLIC,
        };
        assert_eq!(
            rules.verdict(PUBLIC, true, false, false, false),
            Verdict::Blocked
        );
        assert_eq!(
            rules.verdict(PRIVATE, true, false, false, false),
            Verdict::Allowed
        );
        assert_eq!(
            rules.verdict(PRIVATE, true, true, false, false),
            Verdict::Blocked
        );
        assert_eq!(
            rules.verdict(PUBLIC, false, true, false, false),
            Verdict::Off
        );
        assert_eq!(
            rules.verdict(DOMAIN, true, false, false, true),
            Verdict::Blocked
        );
        assert_eq!(
            rules.verdict(DOMAIN, true, false, false, false),
            Verdict::Undecided
        );
        assert_eq!(combined(&[]), Verdict::Unknown);
        assert_eq!(
            combined(&[Verdict::Allowed, Verdict::Blocked]),
            Verdict::Blocked
        );
        assert_eq!(
            combined(&[Verdict::Allowed, Verdict::Off]),
            Verdict::Allowed
        );
    }
    #[test]
    fn only_offers_the_control_panel_when_permission_is_missing() {
        for verdict in [
            Verdict::Unknown,
            Verdict::Allowed,
            Verdict::Off,
            Verdict::Blocked,
            Verdict::Undecided,
        ] {
            let (text, show) = description(Some(&Status {
                verdict,
                profile: PUBLIC,
                network: Some("Guest Wi-Fi".into()),
                others: vec!["Other product".into()],
            }));
            assert_eq!(
                show,
                matches!(verdict, Verdict::Blocked | Verdict::Undecided)
            );
            assert!(text.contains("Other product"));
            if verdict == Verdict::Blocked {
                assert!(text.contains("Guest Wi-Fi") && text.contains("public"));
            }
        }
        assert!(!description(None).1);
    }
}
