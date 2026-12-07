# MCP servers

Agents can use the tools of any [Model Context Protocol](https://modelcontextprotocol.io)
server: GitHub, Slack, databases, your own. You list the servers once per
machine and grant each agent the ones it needs.

```bash
# A local server (a program Habitat starts)
habitat mcp add files -- npx -y @modelcontextprotocol/server-filesystem ~/Documents/notes

# A remote server (Streamable HTTP), with a token from the environment
habitat mcp add github --url https://api.githubcopilot.com/mcp/ \
  --header 'Authorization: Bearer ${GITHUB_TOKEN}'

habitat mcp tools github                 # starts it and lists its tools
habitat grant notes-agent --mcp github   # this agent may use them
habitat run notes-agent
```

The agent sees each tool as `mcp.SERVER.TOOL`, for example
`mcp.github.create_issue`.

## Bring your Claude Code servers

Servers are kept in `mcp.json` in the Habitat home, in the same format as
Claude Code's `.mcp.json`. Copy the ones you already use:

```bash
habitat mcp import .mcp.json        # a project's servers
habitat mcp import ~/.claude.json   # your user-level servers
habitat mcp list
```

`${VAR}` and `${VAR:-default}` in commands, environment values, URLs and
headers are read from the environment when the agent runs, so tokens stay
out of the file. A variable that is not set stops that server from starting,
with a note; the agent runs without it.

## What runs where

- **Servers run on this machine, as you**, not inside the agent's VM. That is
  why each one needs a grant: a server can do whatever its program or token
  allows. Grant only the servers an agent's task needs.
- Their network traffic does not go through the agent's broker; the
  server's own settings and token decide what it reaches.
- Servers are never read from the agent's workspace: the agent could write
  that file, so only `mcp.json`, which you manage, counts.
- Grants stay with the machine. An agent that moves elsewhere needs the
  server added and granted there too.

## Interrupted calls

Tools the server marks read-only (`readOnlyHint`) run again if an agent is
interrupted in the middle of a call. Any other tool may change something
outside the agent (open an issue, send a message), so an interrupted call
is not repeated: the agent is told it may or may not have happened, and
checks before trying again.

## Limiting tools

The definition's `tools:` list can name a whole server: `mcp.github` (or
`mcp.github.*`) allows all its tools, `mcp` allows every granted server, and
`mcp.github.search_issues` allows one tool.

```yaml
tools: [file.read, file.write, mcp.github.search_issues, mcp.github.create_issue]
```
