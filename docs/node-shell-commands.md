# Node-shell commands

A node shell can run a command on your machine instead of starting a pod: for example, when your nodes are reachable over SSH. Add one in **Settings → Edit Node Shells…** with the terminal button. orlens fills in the placeholders for the node and runs the line with `/bin/sh -c` in a terminal tab. The same values are also set as environment variables, for scripts. Hover the **?** next to the command for this list:

| Placeholder | Environment variable | Value |
|---|---|---|
| `{node}` | `ORLENS_NODE` | The node's name |
| `{node_ip}` | `ORLENS_NODE_IP` | The node's internal IP (empty if it has none) |
| `{context}` | `ORLENS_CONTEXT` | The kubeconfig context |
| `{cluster}` | `ORLENS_CLUSTER` | The cluster name of the context |
| `{kubeconfig}` | `KUBECONFIG` | A temporary kubeconfig set to the context, removed with the tab |
| `{kubeconfig_source}` | `ORLENS_KUBECONFIG_SOURCE` | The kubeconfig file that defines the context (empty if pasted) |
| `{kubeconfig_dir}` | `ORLENS_KUBECONFIG_DIR` | The folder of that file (empty if pasted) |

Values are shell-quoted for you, so don't quote placeholders yourself. `${…}` and other braces are left to the shell. Example, for an SSH config kept next to each cluster's kubeconfig:

```toml
[[node_shell.commands]]
name = "ssh"
command = "ssh -F {kubeconfig_dir}/ssh-config {node} -t 'sudo su -'"
```
