FROM debian:trixie

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential pkg-config ca-certificates curl git \
    autoconf automake libtool \
    dovecot-core dovecot-imapd dovecot-lmtpd dovecot-dev \
    libxapian-dev libicu-dev libsqlite3-dev sqlite3 \
    && rm -rf /var/lib/apt/lists/*

# Rust toolchain (stable, minimal profile)
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH="/root/.cargo/bin:${PATH}"

WORKDIR /work
