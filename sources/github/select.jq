# Every page's threads, slurped: those whose owner is in $orgs, the newest copy of each thread,
# oldest first. $orgs separates owners with spaces or commas and matches regardless of case.
($orgs | ascii_downcase | [splits("[\\s,]+") | select(. != "")]) as $allowed
| map(select((.repo | split("/")[0] | ascii_downcase) as $owner | any($allowed[]; . == $owner)))
| group_by(.external_id) | map(max_by(.updated_at)) | sort_by(.updated_at, .external_id) | .[]
