# syntax=docker/dockerfile:1.7
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

FROM ghcr.io/amacneil/dbmate:2
COPY db/migrations /db/migrations
