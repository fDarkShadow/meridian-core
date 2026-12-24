# syntax=docker/dockerfile:1.7
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

# The builder runs on the machine that builds and compiles for the other architecture. Only the
# binary leaves it.
FROM --platform=$BUILDPLATFORM rust:1.100-trixie AS builder
WORKDIR /build

ARG TARGETARCH
RUN [ "$TARGETARCH" = "$(dpkg --print-architecture)" ] || { \
        apt-get update \
        && apt-get install -y --no-install-recommends "crossbuild-essential-$TARGETARCH" \
        && rm -rf /var/lib/apt/lists/*; \
    }

ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc \
    CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-g++ \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc \
    CXX_x86_64_unknown_linux_gnu=x86_64-linux-gnu-g++

COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY wit ./wit
COPY db/migrations ./db/migrations

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target,id=target-$TARGETARCH \
    case "$TARGETARCH" in \
        amd64) target=x86_64-unknown-linux-gnu ;; \
        arm64) target=aarch64-unknown-linux-gnu ;; \
        *) echo "unknown architecture $TARGETARCH" && exit 1 ;; \
    esac \
    && rustup target add "$target" \
    && cargo build --release --locked --target "$target" -p meridian-core \
    && cp "target/$target/release/meridian-core" /meridian-core

# No shell, no package manager, and a user without privileges.
FROM gcr.io/distroless/cc-debian13:nonroot AS runtime

COPY --from=builder /meridian-core /app/meridian-core

USER nonroot:nonroot
EXPOSE 8080
ENTRYPOINT ["/app/meridian-core"]
