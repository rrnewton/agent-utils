"""Counts-only model token usage over ingested wrkviz archives.

This module reads only turn metadata (team, provider, model, timestamps and the four
stored token counters). It never reads event text, tool text or any transcript content,
so its output is safe to paste into reports: group keys and integer counts only, with a
coverage block that names every gap instead of folding it into a zero.
"""

from __future__ import annotations

import json
from collections.abc import Sequence
from dataclasses import dataclass
from datetime import date, datetime
from pathlib import Path
from zoneinfo import ZoneInfo

from wrkviz.archive import JsonValue, canonical_json
from wrkviz.build_store import ingested_team_slugs
from wrkviz.model import TeamData, TurnUsage
from wrkviz.pipeline import load_archived_team


USAGE_QUERY_SCHEMA_VERSION = 1

_BY_FIELDS = ("team", "model", "day")

#: Group label for usage-bearing turns whose source named no model.
NO_MODEL = "(no model recorded)"


@dataclass(frozen=True)
class UsageGroup:
    """Summed counters for one (team, model, day) group, in the requested key order."""

    key: tuple[str, ...]
    turns: int
    usage: TurnUsage


@dataclass(frozen=True)
class UsageGap:
    """A named reason some turns carry no counters, with the turn count it covers."""

    name: str
    turns: int


@dataclass(frozen=True)
class UsageReport:
    """The full counts-only answer: groups plus coverage."""

    by: tuple[str, ...]
    since: date | None
    until: date | None
    groups: tuple[UsageGroup, ...]
    teams_read: int
    sessions_read: int
    sessions_without_usage: int
    turns_read: int
    turns_with_usage: int
    gaps: tuple[UsageGap, ...]

    def to_mapping(self) -> dict[str, JsonValue]:
        """Return the report as a JSON-compatible object."""

        groups: list[JsonValue] = []
        for group in self.groups:
            item: dict[str, JsonValue] = {}
            for field, value in zip(self.by, group.key, strict=True):
                item[field] = value
            item["turns"] = group.turns
            item["input_tokens"] = group.usage.input_tokens
            item["output_tokens"] = group.usage.output_tokens
            item["cache_read_tokens"] = group.usage.cache_read_tokens
            item["cache_creation_tokens"] = group.usage.cache_creation_tokens
            item["total_tokens"] = group.usage.total_tokens
            item["uncached_tokens"] = group.usage.uncached_tokens
            groups.append(item)
        return {
            "schema_version": USAGE_QUERY_SCHEMA_VERSION,
            "command": "usage",
            "by": list(self.by),
            "since": self.since.isoformat() if self.since else None,
            "until": self.until.isoformat() if self.until else None,
            "total_definition": "total = input + output + cache_read + cache_creation",
            "uncached_definition": "uncached = input + output",
            "groups": groups,
            "coverage": {
                "teams_read": self.teams_read,
                "sessions_read": self.sessions_read,
                "sessions_without_usage": self.sessions_without_usage,
                "turns_read": self.turns_read,
                "turns_with_usage": self.turns_with_usage,
                "turns_without_usage": self.turns_read - self.turns_with_usage,
                "gaps": [
                    {"name": gap.name, "turns": gap.turns} for gap in self.gaps
                ],
            },
        }


def parse_by(value: str) -> tuple[str, ...]:
    """Validate a `--by` list: a comma-joined subset of team,model,day, order kept."""

    fields = tuple(part.strip() for part in value.split(",") if part.strip())
    if not fields:
        raise ValueError("--by must name at least one of team, model, day")
    unknown = [field for field in fields if field not in _BY_FIELDS]
    if unknown:
        raise ValueError(f"--by names unknown field(s): {', '.join(unknown)}")
    if len(set(fields)) != len(fields):
        raise ValueError("--by names a field twice")
    return fields


def _turn_day(team: TeamData, started_at_ms: int) -> date:
    zone = ZoneInfo(team.display_timezone)
    return datetime.fromtimestamp(started_at_ms / 1000, tz=zone).date()


def archive_usage(
    root: Path,
    *,
    teams: Sequence[str] = (),
    by: Sequence[str] = ("team", "model"),
    since: date | None = None,
    until: date | None = None,
) -> UsageReport:
    """Sum stored turn counters in *root*, grouped as requested, gaps named.

    The day bucket and the since/until window use each team's own display timezone;
    `since` is inclusive and `until` is exclusive, matching the other query commands'
    end-time convention. Turns without counters never enter a group: they are counted
    in coverage under a named gap (`pre-usage-archive` for an unstamped team
    whose provider can carry counters, otherwise `<provider>-no-usage-fields`). A session counts as
    without usage only when none of its turns in the window carries counters,
    so a mixed session raises `turns_without_usage` but not
    `sessions_without_usage`.
    """

    by_fields = tuple(by)
    slugs = tuple(teams) if teams else ingested_team_slugs(root)
    if not slugs:
        raise ValueError(f"no ingested teams found in {root}")
    if len(set(slugs)) != len(slugs):
        raise ValueError("usage query team selection contains duplicates")
    totals: dict[tuple[str, ...], tuple[int, TurnUsage]] = {}
    sessions: set[tuple[str, str]] = set()
    sessions_with_usage: set[tuple[str, str]] = set()
    turns_read = 0
    turns_with_usage = 0
    gap_turns: dict[str, int] = {}
    for slug in slugs:
        team = load_archived_team(root, slug)
        for turn in team.turns:
            day = _turn_day(team, turn.started_at_ms)
            if since is not None and day < since:
                continue
            if until is not None and day >= until:
                continue
            turns_read += 1
            session = (team.team_slug, turn.thread_id)
            sessions.add(session)
            if turn.usage is None:
                # The ingest stamp decides the label: an unstamped team predates
                # usage extraction; a stamped team's source simply carried none.
                # Orc and claude-history never carry counters at all, so their
                # gap is the provider's, stamped or not.
                gap = (
                    f"{team.provider}-no-usage-fields"
                    if team.usage_counters_recorded
                    or team.provider in ("orc", "claude-history")
                    else "pre-usage-archive"
                )
                gap_turns[gap] = gap_turns.get(gap, 0) + 1
                continue
            turns_with_usage += 1
            sessions_with_usage.add(session)
            values = {
                "team": team.team_slug,
                "model": turn.model or NO_MODEL,
                "day": day.isoformat(),
            }
            key = tuple(values[field] for field in by_fields)
            count, summed = totals.get(key, (0, TurnUsage(0, 0, 0, 0)))
            totals[key] = (count + 1, summed + turn.usage)
    groups = tuple(
        UsageGroup(key=key, turns=count, usage=summed)
        for key, (count, summed) in sorted(totals.items())
    )
    gaps = tuple(
        UsageGap(name=name, turns=count)
        for name, count in sorted(gap_turns.items())
    )
    return UsageReport(
        by=by_fields,
        since=since,
        until=until,
        groups=groups,
        teams_read=len(slugs),
        sessions_read=len(sessions),
        sessions_without_usage=len(sessions - sessions_with_usage),
        turns_read=turns_read,
        turns_with_usage=turns_with_usage,
        gaps=gaps,
    )


def _format_usage_text(report: UsageReport) -> str:
    by = ",".join(report.by)
    since = report.since.isoformat() if report.since else "project start"
    until = report.until.isoformat() if report.until else "project end"
    lines = [
        "Model token usage (counts only)",
        f"Grouped by: {by}; window: {since} .. {until} (until exclusive)",
        "total = input + output + cache_read + cache_creation (tokens processed); "
        "uncached = input + output",
        "",
    ]
    header = [field.title() for field in report.by] + [
        "Turns",
        "Input",
        "Output",
        "Cache read",
        "Cache creation",
        "Total",
        "Uncached",
    ]
    lines.append("  ".join(header))
    for group in report.groups:
        row = list(group.key) + [
            f"{group.turns:,}",
            f"{group.usage.input_tokens:,}",
            f"{group.usage.output_tokens:,}",
            f"{group.usage.cache_read_tokens:,}",
            f"{group.usage.cache_creation_tokens:,}",
            f"{group.usage.total_tokens:,}",
            f"{group.usage.uncached_tokens:,}",
        ]
        lines.append("  ".join(row))
    lines.extend(
        (
            "",
            "Coverage",
            f"Teams read: {report.teams_read:,}",
            f"Sessions read: {report.sessions_read:,}",
            f"Sessions without usage: {report.sessions_without_usage:,}",
            f"Turns read: {report.turns_read:,}",
            f"Turns with usage: {report.turns_with_usage:,}",
            f"Turns without usage: {report.turns_read - report.turns_with_usage:,}",
        )
    )
    for gap in report.gaps:
        lines.append(f"Gap: {gap.name} ({gap.turns:,} turns)")
    return "\n".join(lines) + "\n"


def _format_usage_markdown(report: UsageReport) -> str:
    by = ", ".join(report.by)
    lines = [
        "# Model token usage (counts only)",
        "",
        f"Grouped by: {by}. total = input + output + cache_read + cache_creation "
        "(tokens processed); uncached = input + output.",
        "",
    ]
    headers = [field.title() for field in report.by] + [
        "Turns",
        "Input",
        "Output",
        "Cache read",
        "Cache creation",
        "Total",
        "Uncached",
    ]
    lines.append("| " + " | ".join(headers) + " |")
    lines.append("| " + " | ".join(["---"] + ["---:"] * (len(headers) - 1)) + " |")
    for group in report.groups:
        row = list(group.key) + [
            f"{group.turns:,}",
            f"{group.usage.input_tokens:,}",
            f"{group.usage.output_tokens:,}",
            f"{group.usage.cache_read_tokens:,}",
            f"{group.usage.cache_creation_tokens:,}",
            f"{group.usage.total_tokens:,}",
            f"{group.usage.uncached_tokens:,}",
        ]
        lines.append("| " + " | ".join(row) + " |")
    lines.extend(
        (
            "",
            "## Coverage",
            "",
            f"- Teams read: {report.teams_read:,}",
            f"- Sessions read: {report.sessions_read:,}",
            f"- Sessions without usage: {report.sessions_without_usage:,}",
            f"- Turns read: {report.turns_read:,}",
            f"- Turns with usage: {report.turns_with_usage:,}",
            f"- Turns without usage: {report.turns_read - report.turns_with_usage:,}",
        )
    )
    for gap in report.gaps:
        lines.append(f"- Gap: {gap.name} ({gap.turns:,} turns)")
    return "\n".join(lines) + "\n"


def format_usage(report: UsageReport, output_format: str) -> str:
    """Render a usage report as text, Markdown or JSON; never transcript content."""

    if output_format == "json":
        return canonical_json(report.to_mapping())
    if output_format == "jsonl":
        return json.dumps(report.to_mapping(), ensure_ascii=False, sort_keys=True) + "\n"
    if output_format == "markdown":
        return _format_usage_markdown(report)
    if output_format == "text":
        return _format_usage_text(report)
    raise ValueError(f"unsupported query output format {output_format!r}")


__all__ = [
    "NO_MODEL",
    "UsageGap",
    "UsageGroup",
    "UsageReport",
    "archive_usage",
    "format_usage",
    "parse_by",
]
