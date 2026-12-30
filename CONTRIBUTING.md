# Contributing

Everyone is welcome to contribute. Issues and pull requests may be written in English or Spanish.

## Start a conversation

Use an issue to report a problem or propose an idea. Include enough detail to reproduce a problem or explain who would benefit from an idea. Open an issue before starting a large change so the maintainer can discuss it with you. Report security vulnerabilities privately instead; see [SECURITY.md](SECURITY.md).

## Make a change

Fork the repository, create a branch in your fork, and open a pull request (PR) against `master`. Every change, including the maintainer's, goes through a PR; nobody pushes directly to `master`. The maintainer reviews and merges PRs.

Keep each PR to one purpose and roughly 400 changed lines at most. Explain what and why, describe the tests you ran, add tests where appropriate, and update documentation for changed behavior. Use Conventional Commits for commit messages, such as `fix: handle missing device` or `docs: clarify setup`. AI-assisted contributions are welcome if you understand and have tested your changes. Contributions are licensed under the [MIT License](LICENSE); see the README for third-party exceptions.

## Project rules

- Spanish is the assistant's only supported language and the language of its visible texts; code and documentation are in English.
- Sensitive actions always require approval by a person.
- Never use real personal data in tests or examples; use fictional data such as «Villa Ejemplo».
- Custom skills belong to each installation and must never be committed.
- Make database changes through a new migration, never by editing an existing one.

## Build and checks

Run these from the repository root. See [Development](README.md#development) for prerequisites and platform-specific details.

```sh
cargo build
cargo test --workspace
node --test apps/nova-control/tools/*.cjs
node --test apps/nova-pwa/test/*.mjs
node --test crates/nova-core/web/tools/test-*.cjs
node apps/nova-pwa/build.mjs
```

For speech script changes, run the relevant checks:

```sh
python3 deploy/linux/test-kokoro.py
python3 deploy/linux/test-parakeet.py
```

For firmware changes, the [firmware guide](firmware/esp32/README.md) describes prerequisites, board builds and host checks:

```sh
bash firmware/esp32/build.sh
make -C firmware/esp32/host test
make -C firmware/esp32/host interop
```

For Windows control app changes, follow the Windows-specific build and test instructions in [Development](README.md#development). Report any checks you could not run and why.

GitHub runs these checks on every pull request, except the firmware and the Windows desktop app; a maintainer has to allow the first run for new contributors.
