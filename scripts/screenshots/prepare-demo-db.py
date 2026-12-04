#!/usr/bin/env python3
"""Prepare a disposable copy of a real control-plane database for screenshots.

The copy is never written back to the source. The script changes display names,
replaces NIC addresses with RFC 5737 / locally-administered documentation values,
refreshes the last-seen/observed timestamps to the capture window, and adds one
loopback-only admin user. It deliberately does **not** invent observed state: VM
health, node state, and topology validation stay exactly as the source database
reports them. #794 records that the current control plane does not report network
observed state, so the demo database keeps that state absent.

Usage:
    CHV_CAPTURE_NOW=2026-12-04T12:00:00Z prepare-demo-db.py DB_PATH USERNAME PASSWORD_HASH

CHV_CAPTURE_NOW is optional. When set, every refreshed timestamp and relative
offset is anchored to that instant instead of the current clock.
"""

from __future__ import annotations

import datetime as dt
import os
import sqlite3
import sys

DEMO_VM_NAMES = ["api-01", "web-01", "db-01", "cache-01", "batch-01"]
DRAFT_ID = "demo-web-tier-draft"
DRAFT_SOURCE = "starter-03-three-tier-web"


def capture_now() -> dt.datetime:
    """Return the fixed capture time when CHV_CAPTURE_NOW is set."""
    raw = os.environ.get("CHV_CAPTURE_NOW")
    if raw:
        try:
            value = dt.datetime.fromisoformat(raw.replace("Z", "+00:00"))
        except ValueError as exc:
            raise SystemExit(f"invalid CHV_CAPTURE_NOW: {raw!r}") from exc
        if value.tzinfo is None:
            value = value.replace(tzinfo=dt.timezone.utc)
        return value.astimezone(dt.timezone.utc).replace(microsecond=0)
    return dt.datetime.now(dt.timezone.utc).replace(microsecond=0)


def utc_now() -> str:
    return capture_now().strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_ts(value: str | None) -> dt.datetime | None:
    if not value:
        return None
    try:
        return dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None


def fmt(value: dt.datetime | None) -> str | None:
    if not value:
        return None
    if value.tzinfo is None:
        value = value.replace(tzinfo=dt.timezone.utc)
    return value.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def has_table(conn: sqlite3.Connection, name: str) -> bool:
    return (
        conn.execute(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?", (name,)
        ).fetchone()
        is not None
    )


def has_column(conn: sqlite3.Connection, table: str, column: str) -> bool:
    return any(row[1] == column for row in conn.execute(f"PRAGMA table_info({table})"))


def seed_admin(conn: sqlite3.Connection, username: str, password_hash: str) -> None:
    user_id = "screenshots-admin"
    conn.execute("DELETE FROM users WHERE username = ? AND user_id <> ?", (username, user_id))
    conn.execute(
        """
        INSERT INTO users (user_id, username, password_hash, role, must_change_password)
        VALUES (?, ?, ?, 'admin', 0)
        ON CONFLICT(user_id) DO UPDATE SET
            username = excluded.username,
            password_hash = excluded.password_hash,
            role = 'admin',
            must_change_password = 0
        """,
        (user_id, username, password_hash),
    )


def sanitize_node(conn: sqlite3.Connection, now: str) -> None:
    node_ids = [
        row[0] for row in conn.execute("SELECT node_id FROM nodes ORDER BY node_id")
    ]
    for index, node_id in enumerate(node_ids):
        name = f"hv-{index + 1:02d}"
        conn.execute(
            """
            UPDATE nodes
            SET hostname = ?,
                display_name = ?,
                agent_ws_address = '',
                last_seen_at = ?
            WHERE node_id = ?
            """,
            (name, name, now, node_id),
        )
    conn.execute(
        """
        UPDATE node_observed_state
        SET observed_at = ?,
            updated_at = ?,
            last_seen_at = ?
        WHERE node_id IN (SELECT node_id FROM nodes)
        """,
        (now, now, now),
    )


def sanitize_vms(conn: sqlite3.Connection, now: str) -> None:
    running_rows = conn.execute(
        """
        SELECT v.vm_id
        FROM vms v
        JOIN vm_observed_state o ON o.vm_id = v.vm_id
        WHERE lower(o.runtime_status) = 'running'
        ORDER BY v.created_at, v.vm_id
        """
    ).fetchall()
    running = [row[0] for row in running_rows]
    all_rows = conn.execute("SELECT vm_id FROM vms ORDER BY created_at, vm_id").fetchall()
    all_ids = [row[0] for row in all_rows]
    ordered = running + [vm_id for vm_id in all_ids if vm_id not in running]
    for index, vm_id in enumerate(ordered):
        name = DEMO_VM_NAMES[index] if index < len(DEMO_VM_NAMES) else f"demo-{index + 1:02d}"
        conn.execute("UPDATE vms SET display_name = ? WHERE vm_id = ?", (name, vm_id))

    # Keep the demo volume names aligned with the VM names without pretending
    # there is a one-to-one attachment the schema does not carry.
    volumes = [
        row[0]
        for row in conn.execute(
            "SELECT volume_id FROM volumes ORDER BY created_at, volume_id"
        ).fetchall()
    ]
    for index, volume_id in enumerate(volumes):
        label = DEMO_VM_NAMES[index] if index < len(DEMO_VM_NAMES) else f"demo-{index + 1:02d}"
        conn.execute(
            "UPDATE volumes SET display_name = ? WHERE volume_id = ?",
            (f"{label}-disk", volume_id),
        )

    # The VM detail summary renders the primary IP and L2 identity. Replace
    # every NIC address with documentation ranges so the published images never
    # carry a real network identity.
    if has_table(conn, "vm_nic_desired_state"):
        nic_ids = [
            row[0]
            for row in conn.execute(
                "SELECT nic_id FROM vm_nic_desired_state ORDER BY nic_id"
            ).fetchall()
        ]
        for index, nic_id in enumerate(nic_ids):
            mac = f"02:00:00:{(index >> 16) & 0xFF:02x}:{(index >> 8) & 0xFF:02x}:{index & 0xFF:02x}"
            ip = f"192.0.2.{(index + 10) % 254 + 1}"
            conn.execute(
                """
                UPDATE vm_nic_desired_state
                SET mac_address = ?, ip_address = ?
                WHERE nic_id = ?
                """,
                (mac, ip, nic_id),
            )

    conn.execute(
        """
        UPDATE vm_observed_state
        SET observed_at = ?,
            updated_at = ?
        """,
        (now, now),
    )
    if has_column(conn, "vm_desired_state", "requested_by"):
        conn.execute("UPDATE vm_desired_state SET requested_by = 'admin', updated_by = 'admin'")


def sanitize_networks(conn: sqlite3.Connection) -> None:
    networks = [
        row[0]
        for row in conn.execute(
            "SELECT network_id FROM networks ORDER BY created_at, network_id"
        ).fetchall()
    ]
    for index, network_id in enumerate(networks):
        name = "demo-private" if index == 0 else f"demo-private-{index + 1}"
        conn.execute(
            "UPDATE networks SET display_name = ? WHERE network_id = ?",
            (name, network_id),
        )
    # #794: network observed state is not reported by the current control
    # plane. Do not fabricate a healthy row for a screenshot.
    if has_table(conn, "network_observed_state"):
        conn.execute("DELETE FROM network_observed_state")


def shift_timeline(
    conn: sqlite3.Connection, table: str, time_column: str, now: dt.datetime, newest_offset_minutes: int
) -> None:
    columns = {row[1] for row in conn.execute(f"PRAGMA table_info({table})")}
    selected = ["rowid", time_column]
    if "created_at" in columns:
        selected.append("created_at")
    if "updated_at" in columns:
        selected.append("updated_at")
    rows = conn.execute(f"SELECT {', '.join(selected)} FROM {table}").fetchall()
    parsed = [(row, parse_ts(row[time_column])) for row in rows]
    times = [when for _, when in parsed if when]
    if rows and not times:
        raise SystemExit(
            f"{table}.{time_column}: no parseable timestamps; refusing to publish stale relative times"
        )
    if not times:
        return
    newest = max(times)
    base = now - dt.timedelta(minutes=newest_offset_minutes)
    for row, when in parsed:
        if not when:
            continue
        delta = base - (newest - when)
        assignments = [f"{time_column} = ?"]
        values: list[str | int | None] = [fmt(delta)]
        if "created_at" in columns:
            created = parse_ts(row["created_at"])
            assignments.append("created_at = ?")
            values.append(fmt(delta + (created - when)) if created else None)
        if "updated_at" in columns:
            updated = parse_ts(row["updated_at"])
            assignments.append("updated_at = ?")
            values.append(fmt(delta + (updated - when)) if updated else None)
        values.append(row["rowid"])
        conn.execute(
            f"UPDATE {table} SET {', '.join(assignments)} WHERE rowid = ?", values
        )


def sanitize_timeline(conn: sqlite3.Connection) -> None:
    now = capture_now()
    if has_table(conn, "operations"):
        conn.execute("UPDATE operations SET requested_by = 'admin', updated_by = 'admin'")
        shift_timeline(conn, "operations", "requested_at", now, newest_offset_minutes=2)
    if has_table(conn, "events"):
        if has_column(conn, "events", "requested_by"):
            conn.execute("UPDATE events SET requested_by = 'admin'")
        shift_timeline(conn, "events", "occurred_at", now, newest_offset_minutes=3)


def sanitize_architectures(conn: sqlite3.Connection, now: str) -> None:
    if not has_table(conn, "architecture_topologies"):
        return
    if has_table(conn, "architecture_drift_reports"):
        conn.execute("DELETE FROM architecture_drift_reports")
    row = conn.execute(
        "SELECT design_graph_json FROM architecture_topologies WHERE id = ? AND design_graph_json IS NOT NULL",
        (DRAFT_SOURCE,),
    ).fetchone()
    if not row:
        # Only copy a shipped starter graph. Falling back to an arbitrary row
        # could publish a real operator topology with real resource names.
        row = conn.execute(
            """
            SELECT design_graph_json
            FROM architecture_topologies
            WHERE id LIKE 'starter-%' AND design_graph_json IS NOT NULL
            ORDER BY id
            LIMIT 1
            """
        ).fetchone()
    if not row:
        print(
            "warning: no starter topology graph found; skipping the demo architecture draft",
            file=sys.stderr,
        )
        return
    graph = row[0]
    conn.execute("DELETE FROM architecture_topologies WHERE id = ?", (DRAFT_ID,))
    conn.execute(
        """
        INSERT INTO architecture_topologies
            (id, name, display_name, description, environment, status, owner_user_id,
             design_graph_json, latest_yaml, version_number, created_at, updated_at)
        VALUES (?, ?, ?, ?, 'staging', 'draft', 'screenshots-admin', ?, NULL, 1, ?, ?)
        """,
        (
            DRAFT_ID,
            DRAFT_ID,
            "Production Web Tier",
            "Three-tier web estate for the demo fleet: public web, private app, isolated database. Draft layout in the designer.",
            graph,
            now,
            now,
        ),
    )


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    db_path, username, password_hash = sys.argv[1:]
    conn = sqlite3.connect(db_path)
    conn.row_factory = sqlite3.Row
    try:
        with conn:
            now = utc_now()
            seed_admin(conn, username, password_hash)
            sanitize_node(conn, now)
            sanitize_vms(conn, now)
            sanitize_networks(conn)
            sanitize_timeline(conn)
            sanitize_architectures(conn, now)
        counts = {
            "nodes": conn.execute("SELECT COUNT(*) FROM nodes").fetchone()[0],
            "vms": conn.execute("SELECT COUNT(*) FROM vms").fetchone()[0],
            "volumes": conn.execute("SELECT COUNT(*) FROM volumes").fetchone()[0],
            "networks": conn.execute("SELECT COUNT(*) FROM networks").fetchone()[0],
        }
        print(f"prepared demo database: {counts}")
    finally:
        conn.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
