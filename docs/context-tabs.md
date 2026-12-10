# Context tabs

The contexts window has tabs. **Kubeconfigs** holds the contexts of your default kubeconfig and of the kubeconfigs you loaded. Add your own tabs with **+**: each one is filled either from a **folder** of kubeconfigs, or by two **commands** of yours, for tools that know your clusters and hand out kubeconfigs:

- The **list command** prints one item per line (blank lines and `#` comments are skipped). Its items show in the tab.
- The **fetch command** gets a kubeconfig for item `{name}`. It prints the kubeconfig file's path (its last line), or the kubeconfig YAML itself, which orlens keeps in `~/.orlens/tabs/`. Click an item to fetch it and connect. With **Fetch on connect**, the kubeconfig is fetched again each time one of its contexts is opened, e.g. to renew short-lived credentials. **Fetch all again** runs the fetch command again for every kubeconfig the tab has fetched, and **Fetch kubeconfig again** (right-click a context) for one.

Both commands run on your machine with `/bin/sh -c`; `{name}` and `{tab}` are filled in shell-quoted. Fetched kubeconfigs are scoped to their item so that items never shadow each other's credentials: users and clusters become `item/name`, and a context keeps its name if it contains the item, else becomes the item itself (or `item/name` when there are several). A context whose name is already loaded elsewhere, e.g. in **Kubeconfigs**, is listed in its tab as `tab/name`. A tab can also pick its own default node shell.

The commands run with a terminal of their own, so a tool that asks for a password there (ssh, sudo, git) does not just fail: orlens asks you for it and types it in, then runs the command again. The password is kept until orlens quits, or, if you tick **Save in settings** (or fill in **List password** / **Fetch password** when editing the tab), saved in `settings.toml` as `list_password` / `fetch_password`. Saved passwords are only base64-encoded, which is not encryption: anyone who can read the file can read them.

In `settings.toml`:

```toml
[[context_tabs]]
name = "team-a"
list_command = "my-tool clusters --team a"
fetch_command = "my-tool kubeconfig {name}"
fetch_on_connect = true
node_shell = "ssh"

[[context_tabs]]
name = "lab"
folder = "~/lab/kubeconfigs"
```

The node shell's `{kubeconfig_source}` and `{kubeconfig_dir}` point at the fetched file, so a tool's files kept next to its kubeconfigs (such as an SSH config) can be used.

## Hotbar

The hotbar shows the pinned contexts of the selected tab only. Once you have tabs of your own, the button under **All contexts** switches between them. It is the same selection as the contexts window's tabs, and orlens remembers it across restarts. Right-click a context (in the hotbar or the contexts window) and pick **Edit initials and color…** to choose its avatar's letters (up to three) and color. Leave a field blank to keep the default.

```toml
pinned_contexts = ["prod-eu", "lab-1"]
context_tab = "lab"

[context_avatars."prod-eu"]
initials = "PR"
color = "#e06c6c"
```
