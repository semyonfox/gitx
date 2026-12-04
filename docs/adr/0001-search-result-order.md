# ADR-0001 Search result order

Start the enabled remote lookups before reading local catalogues and join the workers afterwards. Remote requests usually take longest, so this overlaps their wait with local work.

Append the remote candidates after the local ones. Keep the first candidate for each next command, then sort by relevance without rearranging equal matches. This gives on-device results precedence when two sources suggest the same command or tie on relevance.

Give each source up to half of the result slots, rounded up. Fill any spare slots from the ranked overflow so a single large catalogue can still supply results when there are few other matches.
