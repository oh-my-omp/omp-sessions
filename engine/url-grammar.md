sessions:// — read other OMP sessions on this machine (read-only, rendered on each read)
  (omp's own session:// lists this project's sessions and renders one whole transcript; the
  timeline, entries, events, filters and the grep tree below are sessions://)

FIND A SESSION
  omp's `archive` eval global lists projects and sessions, searches prompts and reads recaps
  (archive.projects, archive.sessions, archive.search, archive.prompts, archive.recaps); its
  session ids open here as sessions://<id>/….

READ A SESSION   (<id> = any unique id prefix; listed paths below use the full id)
  sessions://<id>/timeline      active-branch timeline: user, developer, thinking, say, IRC in/out,
                                dispatches and subagent results in full; tool calls one line each
                                as tool(args) status #<result entry> // intent; markers one line
  sessions://<id>/events.jsonl[?q=<jq>]   the same events as JSONL (fields: sid agent turn t kind entry
                                block line url; text | callId tool args intent status resultEntry
                                resultChars durMs | from to | children | id status duration)
  sessions://<id>/entry/<entry-id>   one entry in full; for a tool result: its arguments, intent,
                                     timing and the whole result text
  sessions://<id>/entry/@<line>      the entry on that physical line of raw.jsonl
  sessions://<id>/raw.jsonl          the session file itself (read/grep only; no jq)
  sessions://<id>/agents        transcript tree as JSON: { rows: [{ sid, agent, parent, file, bytes, modified }] }
                                (sessions://here/agents resolves the current session)
  sessions://<id>/agents/       subagent tree; sessions://<id>/agents/<AgentId>/{timeline,events.jsonl,entry/…}
  sessions://<id>/events[?type=…&agent=…&limit=N&offset=N]
                                paginated active-branch events as JSON: { rows, total, offset, next }
                                (default limit 500, max 5000; sessions://here/events resolves the current session)
  sessions://<id>/artifacts/<N>      that session's artifact://N; sessions://<id>/local/<path> its local://
  References to artifact://, agent://, history:// and local:// inside a timeline are already
  rewritten to these sessions:// URLs.

TIMELINE FORMAT
  Header lines start at column 0: HH:MM:SS <kind> #<entry>[.<block>] …; every body line is
  indented two spaces. "── turn N · …" lines open each user turn (grep '^── turn' for an index);
  "── idle …" marks gaps of 5 minutes or more. Clipped text ends with a pointer to entry/<id>.

FILTER BY TYPE   (timeline and events.jsonl, root sessions and subagents)
  ?type=<filter>                 e.g. sessions://<id>/timeline?type=thinking,irc
  sessions://type/<filter>/<path> the same filter as a path prefix, needed under a grep glob
                                 (after a glob segment "?" is glob text): grep path=
                                 sessions://type/thinking/here/2026-10-2*/*/timeline
  <filter> is a comma list (repeated type= and a prefix plus ?type= all add up):
    kinds   user developer thinking say call irc_out irc_in dispatch subresult exec marker
            (header labels work too: calls, result)
    groups  irc = irc_in,irc_out   subagent = dispatch,subresult   tools = call,exec
            ai = thinking,say,irc_out,dispatch
            speech = user,developer,say,irc_in,irc_out,dispatch,subresult
    call:<tool>     events carrying that tool's call (call:bash; call:task = dispatches, call:write = IRC out)
    marker:<what>   one marker kind (marker:compaction, marker:session-exit)
    -<x> or !<x>    exclude; exclusions alone keep everything else (type=-call,-marker)
  Case-insensitive; "-", "_" and spaces are interchangeable inside a name. Filtered timelines keep
  each turn's full counts in its "── turn" line and print a "filter …" header line; jq on a
  filtered events.jsonl continues pages with the same type.

FILTER BY TIME   (timeline and events.jsonl, root sessions and subagents; ANDed with type)
  ?since=<when>&until=<when>     either bound may be left out; e.g. timeline?since=1430&until=1500
  <when>  30m 2h 3d                    that long before now
          2026-10-28                   a local calendar day
          2026-10-28T1430[15[.250]]    a local wall time (a space works in place of T)
          2026-10-28T1430Z  …+0800     with a zone (Z, ±hhmm) the time is absolute
          1430  143015                 a wall time on the session's date; a session spanning several
                                       local dates refuses it and lists them: add the date
  Both bounds include their whole written unit: until=2026-10-28 is the entire day, until=1430
  runs through 14:30:59. Write times without colons (or as 14%3A30): read takes a trailing
  ":<digits>" of a URL as a line selector, so ?until=14:30 arrives as until=14 and fails.
  The "filter …" header line shows the resolved window as [start, end); events outside it do
  not count toward "── idle" gaps. jq on events.jsonl continues pages with the window frozen
  to absolute bounds. No path-prefix form: under a grep glob, narrow by the <YYYY-MM-DD> segment.

GREP (walks only this tree, so each session is searched once)
  sessions://projects/<bucket>/<YYYY-MM-DD>/<full-id>/timeline   and …/agents/<AgentId>/timeline
  sessions://here/…                                              the current project
  e.g. grep pattern path=sessions://here/2026-10-2*/*/timeline ; one grep call covers roughly 7 GB
  of session files in its 30 s budget, so narrow by project and date. raw.jsonl is not listed:
  grep it by its full URL when tool output must be searched. A session file named without a timestamp
  (current.jsonl) takes its id and date from its header; when several files hold one id on one day,
  the date directory lists the id once and its URL opens the stamped file, or without one the file
  whose name sorts first.

JQ  (?q=<filter>&raw=true&compact=true&offset=N&limit=N; ?query=<filter> is the same as ?q=, and the
     first of them counts; percent-encode & and %)
  sessions://<id>/events.jsonl?q=select(.kind=="user")|.text&raw=true
  sessions://<id>/events.jsonl?q=select(.kind=="call" and .status=="error")|{t,tool,args,url}
  sessions://<id>/events.jsonl?q=select(.tool=="bash")|.args.command&raw=true
  sessions://<id>/events.jsonl?q=[., inputs]|map(select(.tool))|group_by(.tool)|map({tool:.[0].tool,n:length})

FROM A HIT TO DETAIL
  timeline hit on a header line   → read sessions://<id>/entry/<entry-id> (the #id on that line)
  timeline hit on a body line     → read sessions://<id>/timeline:<line-10>-<line> and take the header above
  raw.jsonl hit at line L         → read sessions://<id>/entry/@L
  events.jsonl hit                → its url field
