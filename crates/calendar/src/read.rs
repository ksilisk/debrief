//! Finding the meetings in an iCal feed with calcard, and working around what
//! calcard 0.3.14 gets wrong.

use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::icalendar::dates::TimeOrDelta;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarParameter,
    ICalendarParameterName, ICalendarParameterValue, ICalendarProperty, ICalendarStatus,
    ICalendarTransparency, ICalendarValue,
};
use chrono::{DateTime, TimeDelta, Utc};

use crate::{CalendarError, Meeting};

/// One limit for the whole calendar; open series end at the window, so a
/// calendar reaches it only with millions of past occurrences.
const EXPAND_LIMIT: usize = 1_000_000;

/// What exports put in place of the title when they show only busy times.
const PLACEHOLDER_TITLES: [&str; 3] = ["busy", "tentative", "free"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Calendar {
    /// The name the calendar gives itself, if any.
    pub name: Option<String>,
    /// Those that overlap the window, by start.
    pub meetings: Vec<Meeting>,
}

/// Reads the meetings that overlap `from..to`. `zone` is used for times the
/// calendar gives without a time zone.
pub fn read(
    text: &str,
    zone: chrono_tz::Tz,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Calendar, CalendarError> {
    // The parser's error holds the offending text, which may be a meeting title.
    let mut calendar = ICalendar::parse(text).map_err(|_| CalendarError::NotCalendar)?;
    if calendar.components.first().map(|root| &root.component_type)
        != Some(&ICalendarComponentType::VCalendar)
    {
        return Err(CalendarError::NotCalendar);
    }
    let name = calendar.components[0]
        .entries
        .iter()
        .find(|entry| is_named(&entry.name, "X-WR-CALNAME"))
        .and_then(|entry| entry.values.first())
        .and_then(ICalendarValue::as_text)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string);

    name_fixed_offset_zones(&mut calendar);
    mark_utc_series(&mut calendar);
    end_open_series(&mut calendar, to + TimeDelta::days(1));

    let expanded = calendar.expand_dates(Tz::from(zone), EXPAND_LIMIT);
    let mut meetings: Vec<Meeting> = expanded
        .events
        .iter()
        .filter_map(|date| {
            let event = calendar.components.get(date.comp_id as usize)?;
            if !is_meeting(event) {
                return None;
            }
            let end = match date.end {
                TimeOrDelta::Time(end) => end,
                TimeOrDelta::Delta(length) => date.start + length,
            };
            let start = date.start.with_timezone(&Utc);
            let end = end.with_timezone(&Utc);
            if end <= start || end <= from || start >= to {
                return None;
            }
            Some(Meeting {
                key: format!("{}@{}", event.uid().unwrap_or_default(), start.timestamp()),
                title: title(event),
                start,
                end,
            })
        })
        .collect();
    meetings.sort_by(|a, b| (a.start, &a.key).cmp(&(b.start, &b.key)));
    meetings.dedup_by(|a, b| a.key == b.key);
    Ok(Calendar { name, meetings })
}

fn is_named(property: &ICalendarProperty, name: &str) -> bool {
    matches!(property, ICalendarProperty::Other(other) if other.eq_ignore_ascii_case(name))
}

fn events_mut(calendar: &mut ICalendar) -> impl Iterator<Item = &mut ICalendarComponent> {
    calendar
        .components
        .iter_mut()
        .filter(|component| component.component_type == ICalendarComponentType::VEvent)
}

fn first_value<'a>(
    event: &'a ICalendarComponent,
    property: &ICalendarProperty,
) -> Option<&'a ICalendarValue> {
    event
        .property(property)
        .and_then(|entry| entry.values.first())
}

/// Timed, not cancelled and not shown as free.
fn is_meeting(event: &ICalendarComponent) -> bool {
    let all_day = matches!(
        first_value(event, &ICalendarProperty::Dtstart),
        Some(ICalendarValue::PartialDateTime(date)) if !date.has_time()
    );
    let free = matches!(
        first_value(event, &ICalendarProperty::Transp),
        Some(ICalendarValue::Transparency(
            ICalendarTransparency::Transparent
        ))
    ) || event.entries.iter().any(|entry| {
        is_named(&entry.name, "X-MICROSOFT-CDO-BUSYSTATUS")
            && entry
                .values
                .first()
                .and_then(ICalendarValue::as_text)
                .is_some_and(|status| status.eq_ignore_ascii_case("free"))
    });
    !all_day && !free && event.status() != Some(&ICalendarStatus::Cancelled)
}

fn title(event: &ICalendarComponent) -> Option<String> {
    first_value(event, &ICalendarProperty::Summary)
        .and_then(ICalendarValue::as_text)
        .map(str::trim)
        .filter(|title| {
            !title.is_empty()
                && !PLACEHOLDER_TITLES
                    .iter()
                    .any(|placeholder| title.eq_ignore_ascii_case(placeholder))
        })
        .map(str::to_string)
}

/// calcard knows zones only by name. Outlook sometimes defines its own zone,
/// such as "Customized Time Zone", by its offsets; one without daylight saving
/// time gets the matching `Etc/GMT` name. Others fall back to `zone`.
fn name_fixed_offset_zones(calendar: &mut ICalendar) {
    let resolver = calendar.build_tz_resolver();
    let renames: Vec<(String, String)> = calendar
        .timezones()
        .filter_map(|zone| {
            let name = first_value(zone, &ICalendarProperty::Tzid)?.as_text()?;
            if resolver.resolve(name).is_some() {
                return None;
            }
            let offset = single_offset(calendar, zone)?;
            Some((name.to_string(), etc_name(offset)?))
        })
        .collect();
    if renames.is_empty() {
        return;
    }
    for entry in events_mut(calendar).flat_map(|event| event.entries.iter_mut()) {
        for param in &mut entry.params {
            if param.name == ICalendarParameterName::Tzid
                && let ICalendarParameterValue::Text(text) = &mut param.value
                && let Some((_, etc)) = renames.iter().find(|(name, _)| name == text)
            {
                *text = etc.clone();
            }
        }
    }
}

/// The zone's offset from UTC in seconds, when all its observances share one.
fn single_offset(calendar: &ICalendar, zone: &ICalendarComponent) -> Option<i32> {
    let mut offsets = zone
        .component_ids
        .iter()
        .filter_map(|id| calendar.components.get(*id as usize))
        .map(
            |observance| match first_value(observance, &ICalendarProperty::Tzoffsetto) {
                Some(ICalendarValue::PartialDateTime(offset)) => {
                    let seconds = i32::from(offset.tz_hour.unwrap_or_default()) * 3600
                        + i32::from(offset.tz_minute.unwrap_or_default()) * 60;
                    Some(if offset.tz_minus { -seconds } else { seconds })
                }
                _ => None,
            },
        );
    let first = offsets.next()??;
    offsets.all(|offset| offset == Some(first)).then_some(first)
}

/// `Etc/GMT-3` is UTC+3: the names count the other way. Only whole hours have one.
fn etc_name(offset: i32) -> Option<String> {
    if offset % 3600 != 0 {
        return None;
    }
    Some(match offset / 3600 {
        0 => "Etc/UTC".to_string(),
        hours if hours > 0 => format!("Etc/GMT-{hours}"),
        hours => format!("Etc/GMT+{}", -hours),
    })
}

/// calcard reads a repeating series whose start is in UTC ("Z") without a
/// TZID in the default zone instead; naming UTC as its zone fixes that.
fn mark_utc_series(calendar: &mut ICalendar) {
    for event in events_mut(calendar) {
        if event.property(&ICalendarProperty::Rrule).is_none() {
            continue;
        }
        let Some(start) = event.property_mut(&ICalendarProperty::Dtstart) else {
            continue;
        };
        let utc = matches!(
            start.values.first(),
            Some(ICalendarValue::PartialDateTime(date))
                if date.has_zone()
                    && date.tz_hour.unwrap_or_default() == 0
                    && date.tz_minute.unwrap_or_default() == 0
        );
        if utc && start.tz_id().is_none() {
            start.params.push(ICalendarParameter {
                name: ICalendarParameterName::Tzid,
                value: ICalendarParameterValue::Text("UTC".to_string()),
            });
        }
    }
}

/// calcard has one limit for the whole calendar and no window: a series
/// without an end would use the limit up and leave others unread. Ending each
/// such series at `until` keeps it short.
fn end_open_series(calendar: &mut ICalendar, until: DateTime<Utc>) {
    for event in events_mut(calendar) {
        let all_day = matches!(
            first_value(event, &ICalendarProperty::Dtstart),
            Some(ICalendarValue::PartialDateTime(date)) if !date.has_time()
        );
        for entry in &mut event.entries {
            if entry.name != ICalendarProperty::Rrule {
                continue;
            }
            if let Some(ICalendarValue::RecurrenceRule(rule)) = entry.values.first_mut()
                && rule.until.is_none()
                && rule.count.is_none()
            {
                let end = PartialDateTime::from_utc_timestamp(until.timestamp());
                rule.until = Some(if all_day {
                    // A series of all-day events must end on a date.
                    PartialDateTime {
                        year: end.year,
                        month: end.month,
                        day: end.day,
                        ..PartialDateTime::default()
                    }
                } else {
                    end
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    const MOSCOW: chrono_tz::Tz = chrono_tz::Europe::Moscow;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    /// Friday 18 December 2026 and the week after, in Moscow.
    fn week() -> (DateTime<Utc>, DateTime<Utc>) {
        let from = MOSCOW
            .with_ymd_and_hms(2026, 12, 18, 0, 0, 0)
            .single()
            .expect("time");
        (
            from.with_timezone(&Utc),
            (from + TimeDelta::days(7)).with_timezone(&Utc),
        )
    }

    fn calendar(events: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:test\r\n{events}END:VCALENDAR\r\n")
    }

    fn meetings(text: &str) -> Vec<Meeting> {
        let (from, to) = week();
        read(text, MOSCOW, from, to).expect("read").meetings
    }

    fn starts(meetings: &[Meeting]) -> Vec<DateTime<Utc>> {
        meetings.iter().map(|meeting| meeting.start).collect()
    }

    const MOSCOW_ZONE: &str = "BEGIN:VTIMEZONE\r\nTZID:Europe/Moscow\r\nBEGIN:STANDARD\r\n\
TZOFFSETFROM:+0300\r\nTZOFFSETTO:+0300\r\nTZNAME:MSK\r\nDTSTART:19700101T000000\r\n\
END:STANDARD\r\nEND:VTIMEZONE\r\n";

    #[test]
    fn a_weekly_series_leaves_out_skipped_and_cancelled_dates_and_follows_a_move() {
        let text = calendar(&format!(
            "{MOSCOW_ZONE}\
BEGIN:VEVENT\r\nUID:weekly\r\nDTSTART;TZID=Europe/Moscow:20230106T100000\r\n\
DTEND;TZID=Europe/Moscow:20230106T103000\r\nRRULE:FREQ=WEEKLY;BYDAY=FR\r\n\
EXDATE;TZID=Europe/Moscow:20261225T100000\r\nSUMMARY:Weekly sync\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:weekly\r\nRECURRENCE-ID;TZID=Europe/Moscow:20261218T100000\r\n\
DTSTART;TZID=Europe/Moscow:20261218T110000\r\nDTEND;TZID=Europe/Moscow:20261218T113000\r\n\
SUMMARY:Weekly sync, moved\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:daily\r\nDTSTART;TZID=Europe/Moscow:20261201T090000\r\n\
DTEND;TZID=Europe/Moscow:20261201T091500\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:daily\r\nRECURRENCE-ID;TZID=Europe/Moscow:20261219T090000\r\n\
DTSTART;TZID=Europe/Moscow:20261219T090000\r\nDTEND;TZID=Europe/Moscow:20261219T091500\r\n\
STATUS:CANCELLED\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n"
        ));
        let found = meetings(&text);
        let weekly: Vec<&Meeting> = found
            .iter()
            .filter(|meeting| meeting.key.starts_with("weekly@"))
            .collect();
        assert_eq!(weekly.len(), 1);
        assert_eq!(weekly[0].start, utc("2026-12-18T08:00:00Z"));
        assert_eq!(weekly[0].end, utc("2026-12-18T08:30:00Z"));
        assert_eq!(weekly[0].title.as_deref(), Some("Weekly sync, moved"));

        let standups = found
            .iter()
            .filter(|meeting| meeting.key.starts_with("daily@"))
            .count();
        assert_eq!(standups, 6, "seven days, one cancelled");
    }

    #[test]
    fn a_series_that_starts_in_utc_keeps_its_utc_times() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:old\r\nDTSTART:20150101T140000Z\r\nDTEND:20150101T141500Z\r\n\
RRULE:FREQ=DAILY\r\nEXDATE:20261219T140000Z\r\nSUMMARY:Old daily\r\nEND:VEVENT\r\n",
        );
        let found = meetings(&text);
        assert_eq!(found.len(), 6, "seven days, one skipped");
        assert_eq!(found[0].start, utc("2026-12-18T14:00:00Z"));
        assert_eq!(found[1].start, utc("2026-12-20T14:00:00Z"));
    }

    #[test]
    fn outlook_zone_names_and_its_own_fixed_zones_are_read() {
        let text = calendar(
            "BEGIN:VTIMEZONE\r\nTZID:Customized Time Zone\r\nBEGIN:STANDARD\r\n\
DTSTART:16010101T000000\r\nTZOFFSETFROM:+0500\r\nTZOFFSETTO:+0500\r\nEND:STANDARD\r\n\
BEGIN:DAYLIGHT\r\nDTSTART:16010101T000000\r\nTZOFFSETFROM:+0500\r\nTZOFFSETTO:+0500\r\n\
END:DAYLIGHT\r\nEND:VTIMEZONE\r\n\
BEGIN:VEVENT\r\nUID:a\r\nDTSTART;TZID=Russian Standard Time:20261201T093000\r\n\
DTEND;TZID=Russian Standard Time:20261201T094500\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\n\
SUMMARY:Busy\r\nX-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nDTSTART;TZID=W. Europe Standard Time:20261218T160000\r\n\
DTEND;TZID=W. Europe Standard Time:20261218T170000\r\nSUMMARY:Review\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:c\r\nDTSTART;TZID=Customized Time Zone:20261218T130000\r\n\
DTEND;TZID=Customized Time Zone:20261218T140000\r\nSUMMARY:Planning\r\nEND:VEVENT\r\n",
        );
        let found = meetings(&text);
        assert_eq!(
            starts(&found),
            vec![utc("2026-12-18T08:00:00Z"), utc("2026-12-18T15:00:00Z"),],
            "the weekly series ended on 15 December"
        );
        assert_eq!(found[0].title.as_deref(), Some("Planning"));
    }

    #[test]
    fn all_day_free_cancelled_and_empty_events_are_not_meetings() {
        let text = calendar(&format!(
            "{MOSCOW_ZONE}\
BEGIN:VEVENT\r\nUID:birthday\r\nDTSTART;VALUE=DATE:20001218\r\nDTEND;VALUE=DATE:20001219\r\n\
RRULE:FREQ=YEARLY\r\nSUMMARY:Birthday\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:free\r\nDTSTART;TZID=Europe/Moscow:20261218T120000\r\n\
DTEND;TZID=Europe/Moscow:20261218T130000\r\nTRANSP:TRANSPARENT\r\nSUMMARY:Lunch\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:outlook-free\r\nDTSTART;TZID=Europe/Moscow:20261218T130000\r\n\
DTEND;TZID=Europe/Moscow:20261218T140000\r\nX-MICROSOFT-CDO-BUSYSTATUS:FREE\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:cancelled\r\nDTSTART;TZID=Europe/Moscow:20261218T150000\r\n\
DTEND;TZID=Europe/Moscow:20261218T160000\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:reminder\r\nDTSTART;TZID=Europe/Moscow:20261218T170000\r\n\
DTEND;TZID=Europe/Moscow:20261218T170000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:meeting\r\nDTSTART;TZID=Europe/Moscow:20261218T143000\r\n\
DTEND;TZID=Europe/Moscow:20261218T160000\r\nEND:VEVENT\r\n"
        ));
        let found = meetings(&text);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].key,
            format!("meeting@{}", found[0].start.timestamp())
        );
        assert_eq!(found[0].title, None);
    }

    #[test]
    fn open_series_do_not_use_up_the_expansion() {
        let text = calendar(
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20000101T060000Z\r\nDTEND:20000101T061500Z\r\n\
RRULE:FREQ=MINUTELY;INTERVAL=30\r\nSUMMARY:Very often\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:b\r\nDTSTART:20000101T070000Z\r\nDTEND:20000101T071500Z\r\n\
RRULE:FREQ=DAILY\r\nSUMMARY:Daily\r\nEND:VEVENT\r\n",
        );
        let found = meetings(&text);
        let daily = found
            .iter()
            .filter(|meeting| meeting.key.starts_with("b@"))
            .count();
        assert_eq!(daily, 7);
    }

    #[test]
    fn the_calendar_name_and_placeholder_titles() {
        let text = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-WR-CALNAME:Work\r\n{}END:VCALENDAR\r\n",
            "BEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261218T100000Z\r\nDTEND:20261218T110000Z\r\n\
SUMMARY:Busy\r\nEND:VEVENT\r\n"
        );
        let (from, to) = week();
        let calendar = read(&text, MOSCOW, from, to).expect("read");
        assert_eq!(calendar.name.as_deref(), Some("Work"));
        assert_eq!(calendar.meetings.len(), 1);
        assert_eq!(calendar.meetings[0].title, None);
    }

    #[test]
    fn a_web_page_is_not_a_calendar() {
        let (from, to) = week();
        let page = "<!doctype html><html><body>Sign in</body></html>";
        assert!(matches!(
            read(page, MOSCOW, from, to),
            Err(CalendarError::NotCalendar)
        ));
    }
}
