# Installing the Koru MCP server

Instructions for an AI agent (such as Cline) that is setting up Koru's MCP
server for a person. Read the whole file before changing any configuration.

Koru has two MCP servers. **Use the remote server unless the person asks for
the local one.**

| | Remote server | Local server (`koru-mcp`) |
|---|---|---|
| Address | `https://mcp.koru.do/mcp` | A local executable, run as `koru-mcp serve --stdio` |
| Transport | Streamable HTTP | stdio |
| Needs | A Koru account with Koru Cloud | The Koru desktop app installed on the same computer |
| Reaches | Only the Koru Cloud Profiles the person approves | Every workspace on that computer |
| Sign-in | OAuth in the browser | None |

Full documentation: <https://www.koru.do/en/developers/mcp>

## Remote server

### What the person needs first

- **A Koru account with Koru Cloud.** Without Koru Cloud, the sign-in page on
  koru.do says Koru Cloud is needed and connects nothing. You cannot work
  around this from the client; tell the person.
- **At least one Profile that syncs with Koru Cloud.** Cloud sync is turned on
  per Profile in the Koru desktop app. Workspaces that stay on the person's
  devices, or sync only peer to peer, are never reachable through the remote
  server.

### Facts to configure with

- Endpoint: `https://mcp.koru.do/mcp`
- Transport: Streamable HTTP. Do not use the legacy SSE transport.
- Authentication: OAuth 2.1, authorization code flow with PKCE (S256), public
  client. The client registers itself with dynamic client registration (or a
  client ID metadata document).
- **There is no API key, client ID or client secret to ask the person for.**
  Do not add an `Authorization` header, and do not invent a token. The MCP
  client gets a token by signing the person in through the browser.
- Protected resource metadata:
  `https://mcp.koru.do/.well-known/oauth-protected-resource/mcp`
- Authorization server: `https://us.api.koru.do` (registration endpoint
  `https://us.api.koru.do/oauth/register`)
- Scopes: `documents:read`, and `documents:write` for editing. The person
  chooses Read or Read & edit on the consent page.
- MCP protocol revisions accepted: 2025-03-26 to 2026-07-28.

### Cline

Add this entry under `mcpServers` in Cline's MCP settings file
(`cline_mcp_settings.json`; in the Cline panel open MCP Servers, then
Configure, then Configure MCP Servers). Merge it with any servers already
there.

```json
{
  "mcpServers": {
    "koru": {
      "type": "streamableHttp",
      "url": "https://mcp.koru.do/mcp",
      "disabled": false,
      "autoApprove": []
    }
  }
}
```

Set `"type": "streamableHttp"` explicitly: Cline treats an entry without a
`type` as the legacy SSE transport. Leave `autoApprove` empty unless the
person asks otherwise, because the write tools change their documents.

After saving, Cline connects, the server answers `401`, and Cline should open
the browser for the person to sign in (see "On a 401" below). In the Cline
CLI, use the Authorize OAuth option of the MCP wizard to start or restart that
browser sign-in.

### Any other MCP client

Most clients that support remote MCP servers with OAuth accept an entry like
this. Field names vary by client (`type` may be `"http"`, `"streamable-http"`
or `"streamableHttp"`, or be implied by `url`), so check the client's own
docs for the exact spelling.

```json
{
  "mcpServers": {
    "koru": {
      "type": "http",
      "url": "https://mcp.koru.do/mcp"
    }
  }
}
```

Claude Code, in one command:

```sh
claude mcp add --transport http koru https://mcp.koru.do/mcp
```

Then run `/mcp` in a Claude Code session, choose `koru` and sign in in the
browser.

In Claude (web, Desktop and Cowork), the server is added as a custom connector
rather than a config file: Customize, then Connectors, then + Add, then Add
custom connector, with the name `Koru` and the address
`https://mcp.koru.do/mcp`. Keep the sign-in settings Claude detects.

### On a 401

A `401 Unauthorized` from `https://mcp.koru.do/mcp` is expected before
sign-in. It is not a broken server or a wrong URL. The response carries:

```
WWW-Authenticate: Bearer resource_metadata="https://mcp.koru.do/.well-known/oauth-protected-resource/mcp"
```

What to do:

1. Let the client start its OAuth sign-in, which opens koru.do in the
   person's browser. If the client does not open it on its own, use the
   client's own "authenticate" or "sign in" action for the `koru` server
   (Claude Code: `/mcp`, then `koru`).
2. Ask the person to sign in with their Koru account and, on the consent
   page, choose which Profiles to share, Read or Read & edit, and a name for
   the connection, then choose Approve.
3. Reconnect the server in the client and retry.

Do not try to fix a 401 by adding headers, keys or a different URL. If sign-in
succeeds but every call still fails, the most likely causes are that the
account has no Koru Cloud, or that Koru Cloud access has ended (the connection
works again when access returns, without connecting again).

### Check that it works

1. List the server's tools. A Read connection shows only the read tools;
   Read & edit also shows the write tools such as `create_document` and
   `edit_document`.
2. Call `get_documentation` with no arguments and read the result before the
   first edit: it is the editing contract.
3. Call `list_workspaces`. An empty list means no approved Profile syncs with
   Koru Cloud: ask the person to turn on Cloud sync for a Profile in the Koru
   desktop app, or to add that Profile to the connection on
   <https://www.koru.do/en/account/connections>.

The person can rename the connection, switch Read and Read & edit, change its
Profiles or revoke it at any time at
<https://www.koru.do/en/account/connections>.

## Local server (optional)

Use this only if the person wants Koru on this computer without Koru Cloud.
`koru-mcp` ships beside the Koru desktop app on Windows, macOS and Linux, and
talks only to Koru on the same computer. It needs no account, key or sign-in.

The executable's path depends on the platform:

- Windows: `koru-mcp.exe` in the Koru install folder. The Koru Welcome page
  has a row "Manage documents over MCP" with a Copy button that copies the
  exact command for this installation.
- macOS: `/Applications/Koru.app/Contents/MacOS/koru-mcp` (move Koru.app to
  Applications first and open Koru once).
- Linux: `koru-mcp` in the folder the person extracted Koru into.

Cline entry (stdio), with the path for this computer:

```json
{
  "mcpServers": {
    "koru-local": {
      "command": "/Applications/Koru.app/Contents/MacOS/koru-mcp",
      "args": ["serve", "--stdio"],
      "disabled": false,
      "autoApprove": []
    }
  }
}
```

On Windows, write the path with doubled backslashes, for example
`"C:\\path\\to\\Koru\\koru-mcp.exe"`. The Koru window does not need to be
open: the bridge starts Koru's background service if it is not running.

Setup for Claude Code, Claude Desktop, Codex and ChatGPT desktop:
<https://www.koru.do/en/developers/mcp#claude>

## Help

- Documentation, including how to contact Koru about a problem connecting:
  <https://www.koru.do/en/developers/mcp>
