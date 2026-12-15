# Context tabs

The contexts window has tabs. **Kubeconfigs** holds the contexts of your default kubeconfig and of the kubeconfigs you loaded. Add your own tabs with **+**: each one is filled either from a **folder** of kubeconfigs, or by two **commands** of yours, for tools that know your clusters and hand out kubeconfigs:

Click the **?** beside the commands in the tab editor for this summary.

- The **list command** prints one item per line (blank lines, `#` comments and repeats are skipped). Its items show in the tab. It may use `{tab}`, the tab's name.
- The **fetch command** runs for one item, which fills `{name}` (`{tab}` is also available). It prints the kubeconfig file's path (its last line), or the kubeconfig YAML itself, which orlens keeps in `~/.orlens/tabs/`. Printing neither is an error. Click an item to fetch it and connect.
- With **Fetch on connect** (on by default), the kubeconfig is fetched again each time one of its contexts is opened, unless it was fetched in the last 30 seconds, e.g. to renew short-lived credentials. **Fetch all again** runs the fetch command again for every kubeconfig the tab has fetched, and **Fetch kubeconfig again** (right-click a context) for one.

Both commands run on your machine with `/bin/sh -c` (at most two minutes each); `{name}` and `{tab}` are filled in shell-quoted. Fetched kubeconfigs are scoped to their item so that items never shadow each other's credentials: users and clusters become `item/name`, and a context keeps its name if it contains the item, else becomes the item itself (or `item/name` when there are several). A context whose name is already loaded elsewhere, e.g. in **Kubeconfigs**, is listed in its tab as `tab/name`. A tab can also pick its own default node shell.

The commands run with a terminal of their own, so a tool that asks for a password there (ssh, sudo, git) does not just fail: orlens asks you for it and types it in, then runs the command again. The password is kept until orlens quits, or, if you tick **Save in settings** (or fill in **List password** / **Fetch password** when editing the tab), saved in `settings.toml` as `list_password` / `fetch_password`. Saved passwords are only base64-encoded, which is not encryption: anyone who can read the file can read them.

Example: with the list command `my-tool clusters --team {tab}` printing

```
# team clusters
alpha
beta
```

the tab shows `alpha` and `beta`, and clicking `alpha` runs `my-tool kubeconfig {name}` with `{name}` set to `alpha`.

In `settings.toml`:

```toml
[[context_tabs]]
name = "team-a"
list_command = "my-tool clusters --team {tab}"
fetch_command = "my-tool kubeconfig {name}"
fetch_on_connect = true
node_shell = "ssh"

[[context_tabs]]
name = "lab"
folder = "~/lab/kubeconfigs"

[[context_tabs]]
name = "regions"
folder = "~/kubeconfigs/reg-*/oidc-*"
```

## Folder paths with wildcards and regexes

A folder tab's **folder** can also be a path pattern. Each matching file is loaded, and each matching folder loads every kubeconfig directly in it. For example, `~/kubeconfigs/reg-*/oidc-*` loads every `oidc-*` kubeconfig in every `reg-*` folder.

Each path component is matched on its own:

| Pattern | Matches |
|---|---|
| `*` | any characters (or none) |
| `?` | one character |
| `[abc]`, `[a-z]`, `[!abc]` | one character of the set, or not of it |
| `{eu,us}` | either alternative (they can be nested) |
| `**` (a whole component) | any number of folders, none included |
| `re:<regex>` (a whole component) | names the whole regex matches, e.g. `re:reg-(eu\|us)-\d+` |
| `\*` | a literal `*` (works for any character) |

Like a shell, wildcards skip names starting with `.` unless the component starts with `.` too. A `re:` regex can match them. `**` doesn't go into hidden folders or follow symlinked folders, and it stops 16 levels down. Files that aren't kubeconfigs are skipped. If a path with wildcard characters names an existing folder, it is loaded as that folder.

The node shell's `{kubeconfig_source}` and `{kubeconfig_dir}` point at the fetched file, so a tool's files kept next to its kubeconfigs (such as an SSH config) can be used.

## Hotbar

The hotbar shows the pinned contexts of the selected tab only. Once you have tabs of your own, the button under **All contexts** switches between them. The name of the hotbar shown appears under that button: the tab's name for the default hotbar, or the custom hotbar's name in silver. It is the same selection as the contexts window's tabs, and orlens remembers it across restarts. Right-click a context (in the hotbar or the contexts window) and pick **Edit initials and color…** to choose its avatar's letters (up to three) and color. Leave a field blank to keep the default.

### Custom hotbars

The button under **All contexts** also makes hotbars of your own: pick **New hotbar…**, name it, and it is shown at once, in place of the pinned contexts. Pick **Default (by tab)** to go back; **Rename hotbar…** and **Delete hotbar** act on the one shown. Once a custom hotbar exists, each context in the contexts window gets a silver star beside the gold pin star: outlined, click it to add the context to the hotbar shown; filled silver, it is in that hotbar, and clicking removes it. A context can be in several hotbars. Drag avatars to reorder.

```toml
pinned_contexts = ["prod-eu", "lab-1"]
context_tab = "lab"
active_hotbar = "work"

[[custom_hotbars]]
name = "work"
contexts = ["prod-eu", "lab-1"]

[context_avatars."prod-eu"]
initials = "PR"
color = "#e06c6c"
```
