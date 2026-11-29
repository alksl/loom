# A pull request or issue: its web URL, and `upstream` from its state. Only a pull request has
# `merged` and `draft`, so an issue is `open` or `closed`.
{
  url: .html_url,
  upstream: (
    if .merged == true then "merged"
    elif .state == "closed" then "closed"
    elif .draft == true then "draft"
    else "open"
    end
  )
}
