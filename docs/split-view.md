# Split view

A window can show two contexts side by side. Each half is a whole orlens with its own hotbar, sidebar, table, details drawer, dock and status bar, so the two halves can show different contexts, namespaces and resources.

## Opening and closing

- **Open in split view**: right-click a context in the hotbar or the contexts list. The context opens in the pane beside this one. If the window is already split, it opens in the other pane.
- **Open Split View** (`Cmd-\` on macOS, `Ctrl-\` elsewhere; also in Find Action): opens a second pane on the contexts list.
- **Close This Split Pane** (Find Action), or the ✕ at the right end of a pane's status bar: closes that pane, and the other one fills the window.

Drag the divider between the panes to resize them. Shortcuts act on the pane you last clicked or typed in.

## What the panes share

- **Connections.** Both panes use the same client for a context. Disconnecting, or retrying a connection, applies to both panes. Reloading kubeconfigs (loading a file, editing a context tab, reloading settings) refreshes both panes' context lists.
- **Settings and layout.** The sidebar width, dock height and other layout settings are shared. The last pane you resized decides what is saved.

## What each pane keeps to itself

- Log, shell and YAML editor tabs, and port forwards. Closing a pane closes its tabs and stops its port forwards.
- The split itself isn't saved. orlens starts with one pane.
