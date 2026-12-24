# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

variable "REGISTRY" {
  default = "ghcr.io/fdarkshadow/meridian-core"
}

variable "TAG" {
  default = "dev"
}

group "default" {
  targets = ["core", "migrations"]
}

target "core" {
  context    = "."
  dockerfile = "docker/core.Dockerfile"
  tags       = ["${REGISTRY}/core:${TAG}"]
  platforms  = ["linux/amd64", "linux/arm64"]
}

target "migrations" {
  context    = "."
  dockerfile = "docker/migrations.Dockerfile"
  tags       = ["${REGISTRY}/migrations:${TAG}"]
  platforms  = ["linux/amd64", "linux/arm64"]
}
