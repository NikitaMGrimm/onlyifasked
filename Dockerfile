FROM rust:1.100-alpine AS build
# SQLite and the TLS provider compile native code.
RUN apk add --no-cache build-base cmake perl ca-certificates
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked --bin onlyifasked && mkdir /data /temp

FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /src/target/release/onlyifasked /onlyifasked
COPY --from=build --chown=65532:65532 /data /community/data
COPY --from=build --chown=65532:65532 /temp /tmp
USER 65532:65532
WORKDIR /community
VOLUME /community/data
ENTRYPOINT ["/onlyifasked"]
CMD ["run", "/community"]
