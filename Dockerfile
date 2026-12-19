FROM rust:1.95-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs settings.toml settings.clean.toml settings.full.toml ./
COPY src ./src
COPY templates ./templates
COPY static ./static
COPY deploy/render.py ./deploy/render.py
RUN --mount=type=cache,target=/app/target \
    cargo build --locked --release --no-default-features --bin xyzsearch --bin rustxng-index --bin rustxng-wikidump \
    && mkdir /out && cp target/release/xyzsearch target/release/rustxng-index target/release/rustxng-wikidump /out/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl bzip2 python3 poppler-utils poppler-data tesseract-ocr tesseract-ocr-eng tesseract-ocr-jpn mecab mecab-ipadic-utf8 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home xyzsearch \
    && install -d -o xyzsearch /data
WORKDIR /app
COPY --from=build /out/ /usr/local/bin/
COPY LICENSE NOTICE src/localindex/SEGMENTER_LICENSES.txt deploy/start.py deploy/render.py ./
ENV XYZ_MECAB_BIN=/usr/bin/mecab
USER xyzsearch
EXPOSE 8080
ENTRYPOINT ["python3","/app/start.py"]
CMD ["--bind","0.0.0.0","--port","8080"]
