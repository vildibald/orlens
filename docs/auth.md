# Kubeconfig auth and trust

orlens reads your kubeconfig, with OIDC / `kubelogin` exec auth and refresh-token logins.

Auth programs (exec plugins, gcp `cmd-path`) from kubeconfigs pasted or loaded in orlens run only after you trust them, once per file or always for a whole source (or, for a kubeconfig loaded as a file, for every kubeconfig in its folder). The default kubeconfig is trusted as kubectl trusts it. Trust choices are kept in `~/.orlens/trusted-auth`.

Bare auth commands are looked up on the `PATH` orlens started with, then in common install folders (`~/.krew/bin`, `~/.local/bin`, Homebrew, asdf/mise shims and so on). orlens never runs your shell profile to find them, and warns when a resolved program sits where other users could replace it. A login URL that a plugin prints is shown for you to copy, never opened by orlens.
