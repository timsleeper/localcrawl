# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through
[GitHub's private vulnerability reporting](https://github.com/timsleeper/localcrawl/security/advisories/new).
Do not open a public issue for a security problem.

Include:

- the output of `localcrawl --version` and your operating system;
- the command, HTTP request or MCP call that triggers the problem;
- what happened, and what you expected.

The reports I most want are ways around the network policy. That means anything
that makes `localcrawl`, or the headless browser it drives, connect to an
address the policy should block. [Network policy](README.md#network-policy)
lists what it blocks.

## Supported versions

Security fixes go into the latest release only.
