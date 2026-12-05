# Minimal non-privileged runtime image for sstp-usernet.
#
# The binary is a fully static musl build produced by CI (release-musl job) and
# copied into the build context as ./dist/sstp-usernet. No shell, no shared
# libraries, no VPN kernel features, no added capabilities are required.
FROM scratch
COPY dist/sstp-usernet /sstp-usernet
USER 65532:65532
EXPOSE 8443/tcp
ENTRYPOINT ["/sstp-usernet"]
CMD ["serve", "--config", "/config/config.toml"]