# kv-cli is now kovallent

The package is `kovallent` and the command is `kov`:

```bash
pip install kovallent
kov audit
```

This package exists so `pip install -U kv-cli` keeps working. It installs
`kovallent` at the same version, and a `kv-cli` command that prints a note
on stderr and runs `kov` with the same arguments. Output, exit codes and
fingerprints are kov's. The `kv-cli` command will be removed in a later release.

Source: https://github.com/kovallent/kovallent
