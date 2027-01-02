//! The Energy page: how much power the computer draws, its parts, the
//! battery, and the apps using the most. Each figure says whether it was
//! measured or worked out, and the page says what this computer can't tell.

use std::collections::VecDeque;
use std::time::Duration;

use neo::prelude::*;

use crate::meters::{Battery, Charge, Part, Reading, Source, Total};
use crate::power::watts;
use crate::{Msg, Screen, panel};

/// How often the meters are read.
pub const EVERY: Duration = Duration::from_secs(2);
/// The most apps listed.
const APPS: usize = 10;

/// The whole computer's power over the last readings, and the energy it
/// has used since System Monitor started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PowerHistory {
    pub total: VecDeque<f32>,
    /// Watt hours since the first reading.
    pub used: f64,
    /// Whether the figures are of the whole computer, or only the parts metered.
    pub whole: bool,
}

impl PowerHistory {
    pub fn with(&self, r: &Reading) -> PowerHistory {
        let mut h = self.clone();
        if let Some(Total { watts, whole, .. }) = r.total() {
            // What was metered changed (the battery came off the charger, say):
            // the chart starts again, not to mix one with the other.
            if whole != h.whole {
                h.total.clear();
                h.used = 0.0;
                h.whole = whole;
            }
            crate::push(&mut h.total, watts);
            h.used += watts as f64 * r.secs as f64 / 3600.0;
        }
        h
    }
}

/// How the apps' figures were arrived at, as the page explains them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Apps {
    /// The system counts each process's energy: macOS.
    Measured,
    /// The processor's metered power, shared out by processor time.
    Shared,
    /// No meter at all: only each one's share of the processor.
    TimeOnly,
}

pub fn apps_basis(any_energy: bool) -> Apps {
    match (any_energy, cfg!(target_os = "macos")) {
        (true, true) => Apps::Measured,
        (true, false) => Apps::Shared,
        (false, _) => Apps::TimeOnly,
    }
}

/// "Measured", or "Estimated", in the colour for it.
fn basis(measured: bool) -> Element<Msg> {
    if measured { text("Measured").role(TextRole::Caption).tone(Tone::Good).no_wrap().into() } else { text("Estimated").role(TextRole::Caption).tone(Tone::Warn).no_wrap().into() }
}

/// "3 h 5 min".
pub fn duration(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// What the battery is doing, in a line.
pub fn battery_words(b: &Battery) -> String {
    let rate = b.watts.map(watts);
    let left = b.minutes_left.map(duration);
    match (b.charge, rate, left) {
        (Charge::Discharging, Some(r), Some(l)) => format!("Running down at {r} · {l} left"),
        (Charge::Discharging, Some(r), None) => format!("Running down at {r}"),
        (Charge::Discharging, None, Some(l)) => format!("On battery · {l} left"),
        (Charge::Discharging, None, None) => "On battery".into(),
        (Charge::Charging, Some(r), _) => format!("Charging at {r}"),
        (Charge::Charging, None, _) => "Charging".into(),
        (Charge::Full, ..) => "Plugged in, full".into(),
        (Charge::Idle, ..) => "Plugged in, not charging".into(),
    }
}

/// A tile: what it is of, the figure, and a line under it.
fn tile(label: &str, value: String, value_tone: Tone, caption: Element<Msg>) -> Element<Msg> {
    container(column().spacing(4.0).width(Length::Fill).push(text(label.to_owned()).role(TextRole::Label).tone(Tone::Muted)).push(text(value).mono().role(TextRole::Heading).tone(value_tone).no_wrap()).push(caption)).surface(Surface::Well).padding([16.0, 14.0]).width(Length::Fill).into()
}

fn caption(words: impl Into<String>) -> Element<Msg> {
    text(words.into()).role(TextRole::Caption).tone(Tone::Muted).into()
}

/// A tile's caption of two lines: how the figure was arrived at, then where from.
fn two_lines(first: Element<Msg>, second: impl Into<String>) -> Element<Msg> {
    column().spacing(2.0).push(first).push(caption(second)).into()
}

/// A part's tile: its figure measured or not, or a dash.
fn part_tile(label: &str, of: Vec<&Source>) -> Element<Msg> {
    if of.is_empty() {
        return tile(label, "—".into(), Tone::Faint, caption("Not metered here"));
    }
    let w: f32 = of.iter().map(|s| s.watts).sum();
    let measured = of.iter().all(|s| s.measured);
    let from = if of.len() == 1 { of[0].origin.clone() } else { format!("{} meters", of.len()) };
    tile(label, watts(w), Tone::Inherit, two_lines(basis(measured), from))
}

fn source_row(s: &Source) -> Element<Msg> {
    row()
        .spacing(12.0)
        .align(Align::Center)
        .width(Length::Fill)
        .push(column().spacing(2.0).width(Length::Fill).push(text(s.name.clone()).no_wrap()).push(text(format!("{} · {}", s.part.name(), s.origin)).role(TextRole::Caption).tone(Tone::Faint).no_wrap()))
        .push(container(basis(s.measured)).width(80.0))
        .push(text(watts(s.watts)).mono().role(TextRole::Caption).align(Align::End).width(70.0))
        .into()
}

impl Screen {
    pub(crate) fn energy(&self) -> Element<Msg> {
        let Some((reading, history)) = &self.power else {
            let waiting = column().spacing(10.0).align(Align::Center).push(icon(icons::ZAP).size(34.0).tone(Tone::Faint)).push(text("Reading power meters…").tone(Tone::Muted));
            return container(waiting).width(Length::Fill).height(Length::Fill).center().into();
        };
        let procs: Vec<&crate::Proc> = {
            let mut v: Vec<&crate::Proc> = self.reading.procs.iter().collect();
            v.sort_by(|a, b| b.energy.unwrap_or(-1.0).total_cmp(&a.energy.unwrap_or(-1.0)).then(b.cpu.total_cmp(&a.cpu)));
            v
        };
        let any_energy = procs.iter().any(|p| p.energy.is_some());
        if reading.is_empty() && !any_energy {
            return self.no_meters(reading);
        }
        let wide = self.room() >= 640.0;
        let total = reading.total();

        // The whole computer, or as much of it as is metered.
        let headline = match &total {
            Some(t) => {
                let measured = t.whole;
                tile(
                    if t.whole { "Whole computer" } else { "Metered parts" },
                    watts(t.watts),
                    Tone::Accent,
                    two_lines(if t.whole { basis(measured) } else { text("Part of the whole").role(TextRole::Caption).tone(Tone::Warn).no_wrap().into() }, t.from.clone()),
                )
            }
            None if any_energy => {
                let sum: f32 = procs.iter().filter_map(|p| p.energy).sum();
                tile("Your apps", watts(sum), Tone::Accent, two_lines(basis(cfg!(target_os = "macos")), "The processor, added up by app"))
            }
            None => tile("Whole computer", "—".into(), Tone::Faint, caption("Not metered here")),
        };
        let of = |part: Part| reading.sources.iter().filter(|s| s.part == part).collect::<Vec<_>>();
        let battery = match &reading.battery {
            Some(b) => {
                // What it is doing, then how long it will last, a line each.
                let words = battery_words(b);
                let (first, second) = words.split_once(" · ").map_or((words.clone(), String::new()), |(a, b)| (a.to_owned(), b.to_owned()));
                tile("Battery", b.percent.map_or("—".into(), |p| format!("{p:.0}%")), if b.percent.is_some_and(|p| p < 15.0) && b.charge == Charge::Discharging { Tone::Bad } else { Tone::Inherit }, two_lines(caption(first), second))
            }
            None => tile("Battery", "—".into(), Tone::Faint, caption("No battery")),
        };
        let tiles = crate::lines(vec![headline, part_tile("Processor", of(Part::Processor)), part_tile("Graphics", of(Part::Graphics)), battery], if wide { 4 } else { 2 }, 12.0);

        let mut page = column().spacing(16.0).width(Length::Fill).padding(18.0).push(tiles);

        // Over time, with the energy used since System Monitor started.
        if total.is_some() {
            let peak = history.total.iter().copied().fold(5.0f32, f32::max) * 1.15;
            let used = if history.used >= 1.0 { format!("{:.1} Wh", history.used) } else { format!("{:.0} mWh", history.used * 1000.0) };
            let what = if history.whole { "the whole computer" } else { "the metered parts" };
            page = page.push(panel(
                "Power over time",
                format!("{used} used since opened"),
                column().spacing(8.0).width(Length::Fill).push(sparkline(Vec::from(history.total.clone()), 0.0, peak).height(80.0).tone(Tone::Accent)).push(caption(format!("Of {what}, every {} s, up to {} W on the scale", EVERY.as_secs(), peak.round()))),
            ));
        }

        // The apps using the most.
        let kind = apps_basis(any_energy);
        let most = procs.iter().filter_map(|p| p.energy).fold(0.001f32, f32::max);
        let mut apps = column().spacing(10.0).width(Length::Fill);
        for p in procs.iter().filter(|p| if any_energy { p.energy.is_some_and(|e| e > 0.0) } else { p.cpu > 0.0 }).take(APPS) {
            let (share, figure) = match (kind, p.energy) {
                (Apps::TimeOnly, _) | (_, None) => ((p.cpu / 100.0).min(1.0), format!("{:.1}% CPU", p.cpu)),
                (_, Some(w)) => (w / most, watts(w)),
            };
            apps = apps.push(
                row()
                    .spacing(12.0)
                    .align(Align::Center)
                    .width(Length::Fill)
                    .push(text(p.name.clone()).no_wrap().width(Length::Fill))
                    .push(progress_bar(share.clamp(0.0, 1.0)).width(if wide { 160.0 } else { 80.0 }).height(6.0).tone(Tone::Accent))
                    .push(text(figure).mono().role(TextRole::Caption).align(Align::End).width(80.0)),
            );
        }
        let (label, how) = match kind {
            Apps::Measured => (basis(true), "macOS counts the energy each app uses. Apps run by other users, and the system's own, aren't counted without administrator rights."),
            Apps::Shared => (basis(false), "The processor's metered power, shared out by the processor time each app used. Graphics and the rest of the computer aren't in it."),
            Apps::TimeOnly => (text("Processor time").role(TextRole::Caption).tone(Tone::Warn).no_wrap().into(), "There's no processor meter to turn this into watts here, so each app's share of the processor is shown instead."),
        };
        apps = apps.push(row().spacing(8.0).align(Align::Start).width(Length::Fill).push(label).push(text(how).role(TextRole::Caption).tone(Tone::Muted).width(Length::Fill)));

        // Every reading, and where it came from.
        let mut readings = column().spacing(12.0).width(Length::Fill);
        let mut sorted: Vec<&Source> = reading.sources.iter().collect();
        sorted.sort_by_key(|s| s.part);
        for s in sorted {
            readings = readings.push(source_row(s));
        }
        if let Some(b) = &reading.battery {
            readings = readings.push(
                row()
                    .spacing(12.0)
                    .align(Align::Center)
                    .width(Length::Fill)
                    .push(column().spacing(2.0).width(Length::Fill).push(text("Battery")).push(text(battery_words(b)).role(TextRole::Caption).tone(Tone::Faint).no_wrap()))
                    .push(container(basis(true)).width(80.0))
                    .push(text(b.watts.map_or("—".into(), watts)).mono().role(TextRole::Caption).align(Align::End).width(70.0)),
            );
        }
        for why in &reading.missing {
            readings = readings.push(row().spacing(8.0).align(Align::Start).width(Length::Fill).push(icon(icons::INFO).size(14.0).tone(Tone::Faint)).push(text(why.clone()).role(TextRole::Caption).tone(Tone::Muted).width(Length::Fill)));
        }
        let count = reading.sources.len() + reading.battery.is_some() as usize;
        let middle = vec![panel("Apps using the most", String::new(), apps), panel("Where the figures come from", format!("{count} readings"), readings)];
        page = page.push(crate::lines(middle, if self.room() >= 900.0 { 2 } else { 1 }, 16.0));
        scrollable(page).into()
    }

    /// Nothing to read: said plainly, with why.
    fn no_meters(&self, reading: &Reading) -> Element<Msg> {
        let why = if cfg!(target_os = "macos") {
            "This Mac reported no power readings. In a virtual machine that is expected."
        } else if cfg!(windows) {
            "Windows reported no battery and no energy meter here. On a desktop PC, HWiNFO running with Shared Memory Support turned on can give the processor's and the graphics card's power."
        } else {
            "This computer has no battery, and no power meter an app can read. In a virtual machine that is expected."
        };
        let mut none = column().spacing(10.0).align(Align::Center).push(icon(icons::ZAP).size(34.0).tone(Tone::Faint)).push(text("No power readings").role(TextRole::Strong)).push(container(text(why).tone(Tone::Muted).align(Align::Center)).max_width(460.0));
        for m in &reading.missing {
            none = none.push(container(text(m.clone()).role(TextRole::Caption).tone(Tone::Faint).align(Align::Center)).max_width(460.0));
        }
        container(none).width(Length::Fill).height(Length::Fill).center().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meters::Source;

    #[test]
    fn times_and_battery_states_read_plainly() {
        assert_eq!((duration(45), duration(120), duration(185)), ("45 min".into(), "2 h".into(), "3 h 5 min".into()));
        let b = |charge, w, left| Battery { percent: Some(50.0), charge, watts: w, minutes_left: left };
        assert_eq!(battery_words(&b(Charge::Discharging, Some(8.4), Some(190))), "Running down at 8.4 W · 3 h 10 min left");
        assert_eq!(battery_words(&b(Charge::Charging, Some(30.0), None)), "Charging at 30.0 W");
        assert_eq!(battery_words(&b(Charge::Full, None, None)), "Plugged in, full");
    }

    #[test]
    fn the_history_adds_up_energy_and_starts_again_when_what_is_metered_changes() {
        let parts = Reading { sources: vec![Source { part: Part::Processor, name: "p".into(), origin: "t".into(), watts: 36.0, measured: true, counted: true }], secs: 100.0, ..Default::default() };
        let h = PowerHistory::default().with(&parts).with(&parts);
        assert_eq!((h.total.len(), h.whole), (2, false));
        assert!((h.used - 2.0).abs() < 1e-9, "36 W for 200 s is 2 Wh: {}", h.used);
        let on_battery = Reading { battery: Some(Battery { percent: None, charge: Charge::Discharging, watts: Some(10.0), minutes_left: None }), ..parts.clone() };
        let h = h.with(&on_battery);
        assert_eq!((h.total.iter().copied().collect::<Vec<_>>(), h.whole), (vec![10.0], true));
        assert_eq!(PowerHistory::default().with(&Reading::default()), PowerHistory::default(), "nothing read, nothing kept");
    }

    #[test]
    fn the_apps_figures_say_how_they_were_arrived_at() {
        assert_eq!(apps_basis(false), Apps::TimeOnly);
        assert_eq!(apps_basis(true), if cfg!(target_os = "macos") { Apps::Measured } else { Apps::Shared });
    }
}
