Vulnerabilities the change brings in. Look for:

- input that reaches a query, a shell command, a file path, a template or a
  URL without being checked or escaped (injection, path traversal, SSRF);
- missing or weakened checks of who may do something: authentication,
  authorization, one user or tenant reaching another's data;
- secrets in code, logs, error messages or responses; sensitive data stored
  or sent in the clear;
- unsafe defaults: permissive CORS, disabled TLS checks, debug left on, weak
  or home-made cryptography, predictable tokens;
- untrusted data deserialized or executed;
- dependencies added from unknown sources or pinned to known-bad versions.

For each, say how an attacker reaches it and what they get. Use
`rule: security`.
