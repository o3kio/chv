# WebUI Information Architecture

> **Status:** Executive summary. The canonical source for this material is [ADR-045](../adr/045-webui-navigation-model.md) and [left-panel-redesign-spec.md](../left-panel-redesign-spec.md). Update there first; this file is a quick orientation pointer only.

## Top-level navigation

1. Overview
2. Datacenters / Clusters
3. Nodes (shown as "Hosts" in the UI — see below)
4. Virtual Machines (shown as "Instances" in the UI — see below)
5. Volumes
6. Networks
7. Images / Templates
8. Tasks
9. Events / Alerts
10. Maintenance / Upgrades
11. Settings / Access

## UI label mapping

The UI deliberately uses different labels from docs and API routes. The nav shows
"Hosts" for nodes and "Instances" for VMs (ADR-048). Route paths keep
`/nodes` and `/vms`.

## Overview page
Shows:
- fleet health summary
- node readiness summary
- VM status summary
- capacity summary
- active alerts
- recent tasks
- recent failures
- maintenance windows in effect

## Nodes page
List columns:
- node name
- cluster
- state
- CPU usage
- memory usage
- storage summary
- network health
- version
- maintenance state

Node detail tabs:
- Summary
- Virtual Machines
- Volumes
- Networks
- Tasks
- Events
- Configuration

## Virtual Machines page
List columns:
- VM name
- node
- power state
- health
- CPU
- memory
- storage count
- network count
- tags
- last task

VM detail tabs:
- Summary
- Console / Access
- Volumes
- Networks
- Configuration
- Tasks
- Events

## Volumes page
List columns:
- volume name
- backend class
- attached VM
- health
- size
- policy
- node
- last task

## Networks page
List columns:
- network name
- scope
- health
- attached VMs
- public exposure
- last task

## Tasks page
Filters:
- resource type
- status
- time window
- operation type
- node
- actor

## Events / Alerts page
Filters:
- severity
- resource
- state
- acknowledged/unacknowledged
