// Types and calls for calendar links. They mirror app/src-tauri/src/calendar.rs.

import { invoke } from "@tauri-apps/api/core";

export interface CalendarsView {
  /** Offer to record meetings when they start. */
  suggest: boolean;
  /** Offer to record when a call app or a browser holds a call. */
  calls: boolean;
  calendars: CalendarView[];
}

export interface CalendarView {
  id: number;
  name: string;
  /** The server, the only part of the link that is shown. */
  host: string;
  /** The last check that worked, in milliseconds since 1970. */
  checkedAt: number | null;
  /** Why the last check failed. */
  error: string | null;
  /** In the next seven days. */
  meetings: number;
}

export const calendarEvents = {
  /** A calendar was checked, added or removed. */
  changed: "calendars-changed",
  /** A click on a calendar notification: fill in New recording's title. */
  suggestTitle: "suggest-title",
};

export const loadCalendars = () => invoke<CalendarsView>("calendars");
/** Downloads the calendar once to check the link, then saves it. */
export const addCalendar = (link: string, name: string) => invoke<void>("add_calendar", { link, name });
export const removeCalendar = (id: number) => invoke<void>("remove_calendar", { id });
export const suggestMeetings = (on: boolean) => invoke<void>("suggest_meetings", { on });
export const suggestCalls = (on: boolean) => invoke<void>("suggest_calls", { on });

/** "checked just now, 8 meetings in the next 7 days", to follow the host. */
export function calendarStatus(calendar: CalendarView, now: number): string {
  if (calendar.checkedAt === null) return "not checked yet";
  const minutes = Math.floor((now - calendar.checkedAt) / 60_000);
  const when =
    minutes < 1 ? "just now" : minutes < 60 ? `${minutes} min ago` : `${Math.floor(minutes / 60)} h ago`;
  const meetings =
    calendar.meetings === 0
      ? "no meetings"
      : calendar.meetings === 1
        ? "1 meeting"
        : `${calendar.meetings} meetings`;
  return `checked ${when}, ${meetings} in the next 7 days`;
}
