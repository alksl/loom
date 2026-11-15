# A pull request or issue: its web URL, and `upstream` from its state. A merged PR is `closed`.
{url: .html_url, upstream: (if .state == "closed" then "closed" else "open" end)}
