# TLS test fixtures

`localhost-cert.pem` and `localhost-key.pem` are a self-signed certificate and its
private key generated for the MCP HTTPS test only. The certificate is valid for 100
years and covers `DNS:localhost` (plus `IP:127.0.0.1`).

The key is intentionally committed: it protects nothing beyond a loopback test
listener and must never be used outside the test suite.
