FROM rust:1.95-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs settings.toml settings.clean.toml settings.full.toml ./
COPY src ./src
COPY templates ./templates
COPY static ./static
RUN cargo build --locked --release --no-default-features --bins

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates python3 poppler-utils poppler-data mecab mecab-ipadic-utf8 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home xyzsearch \
    && install -d -o xyzsearch /data
WORKDIR /app
COPY --from=build /app/target/release/xyzsearch /app/target/release/rustxng-index /app/target/release/rustxng-wikidump /usr/local/bin/
COPY LICENSE NOTICE src/localindex/SEGMENTER_LICENSES.txt deploy/start.py deploy/render.py ./
ENV XYZ_MECAB_BIN=/usr/bin/mecab
USER xyzsearch
EXPOSE 8080
ENTRYPOINT ["python3","/app/start.py"]
CMD ["--bind","0.0.0.0","--port","8080"]
