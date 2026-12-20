FROM alpine:latest AS builder
RUN apk upgrade -U && apk add alpine-sdk bash curl git && \
    curl https://sh.rustup.rs -sSf | sh -s -- -y --profile minimal
ENV PATH="/root/.cargo/bin:${PATH}"
WORKDIR /app
COPY . .

ARG RUSTFLAGS=""
RUN RUSTFLAGS="${RUSTFLAGS}" cargo install --locked --path . --root ./out

FROM alpine:latest
WORKDIR /app
RUN apk upgrade --no-cache && \
    addgroup -g 10001 app && adduser -u 10001 -G app -h /app -D app

USER app:app
COPY --from=builder /app/out/bin/purrpush /app

CMD ["/app/purrpush"]
