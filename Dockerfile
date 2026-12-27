FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
# The git tag is the version (ADR 8); Cargo.toml and Cargo.lock hold a placeholder.
ARG VERSION=0.0.0
RUN sed -i "s/^version = \".*\"/version = \"$VERSION\"/" Cargo.toml \
    && sed -i "/^name = \"stationmaster\"\$/{n;s/.*/version = \"$VERSION\"/}" Cargo.lock \
    && cargo build --release --locked && mkdir /data

# No shell or package manager: only glibc, certificates, time zones and a user.
FROM gcr.io/distroless/cc-debian12:nonroot
LABEL org.opencontainers.image.source="https://github.com/marshalyard/stationmaster" \
      org.opencontainers.image.description="Decides who may do what: identities and permissions, modelled on AWS IAM" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/stationmaster/
COPY --from=build /src/target/release/stationmaster /usr/local/bin/stationmaster
# A volume mounted here takes this owner, so that it can be written to.
COPY --from=build --chown=65532:65532 /data /var/lib/stationmaster
USER 65532:65532
EXPOSE 8060
ENTRYPOINT ["/usr/local/bin/stationmaster"]
CMD ["run", "/etc/stationmaster/config.yaml"]
