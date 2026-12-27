FROM rust:1.96.0-slim-trixie@sha256:c37af730be4fd8104cbf9aedbd6ab259e51ca2d5437817a0f8680edf66ac6c28 AS build
ARG CARGO_BUILD_JOBS
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates crates
RUN cargo build --release --locked -p fbx-custody-service --features hot-wallet --bin fbx-custody-service

FROM debian:trixie-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2
COPY --from=build /src/target/release/fbx-custody-service /usr/local/bin/fbx-custody-service
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/fbx-custody-service"]
