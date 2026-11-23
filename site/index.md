---
title: Home
layout: home
nav_order: 1
---

# Refract

Plan with one coding agent, implement and review with others.

Refract is a local daemon for coding-agent CLIs. Your interactive agent connects over MCP and acts as the Coordinator. It submits implementation, review, and consult jobs, Refract runs them on worker CLIs, and the Coordinator keeps ownership of every Git commit and verification step.

## Overview

The server in [`server/`](https://github.com/sitien173/refract/blob/main/server) queues jobs, routes them to worker CLIs, and exposes them over MCP and a web dashboard.

## Architecture

![Refract system architecture](https://raw.githubusercontent.com/sitien173/refract/main/docs/diagrams/refract_system_architecture.svg)

## Features

- **Four worker backends.** Route jobs to Codex, Claude Code, Pi, or Antigravity CLIs.
- **Profiles with fallback.** Map each workflow to an ordered list of targets. A circuit breaker skips unhealthy targets.
- **Independent review.** Profiles can send review to a different target from implementation.
- **Durable jobs.** Jobs, sessions, and results persist in a local SQLite store. Jobs running during a restart are marked `interrupted` and can be retried.
- **Worker questions.** A worker can ask the Coordinator a question mid-job with `refract ask`.
- **Live dashboard.** Watch transcripts, cancel, retry, and answer jobs at `http://127.0.0.1:8765/dashboard/`.

## Requirements

- Python 3.12 or newer
- [uv](https://docs.astral.sh/uv/)
- Git
- At least one worker CLI on `PATH`: `codex`, `claude`, `pi`, or `agy`
- An MCP client to act as the Coordinator, such as Claude Code

Source: [README.md](https://github.com/sitien173/refract/blob/main/README.md)
