# One task.upsert params object per notification thread, plus `updated_at` and the API path of
# its subject, which loom-github strips before the upsert.

# The first rule matching the thread's reason and subject type sets its category. A rule without
# `type` matches any type.
def rules: [
  {reason: "review_requested", type: "PullRequest", category: "review"},
  {reason: "ci_activity",      category: "ci"},
  {reason: "security_alert",   category: "security"},
  {reason: "assign",           category: "assigned"}
];

def snake: gsub("(?<a>[a-z0-9])(?<b>[A-Z])"; "\(.a)_\(.b)") | ascii_downcase;

def category:
  . as $t
  | first(rules[] | select(.reason == $t.reason and (.type // $t.subject.type) == $t.subject.type)
                  | .category) // null;

# `repos/<owner>/<name>/pulls/<n>` for a pull request or issue, else null.
def subject_path:
  if (.subject.type == "PullRequest" or .subject.type == "Issue") and .subject.url
  then .subject.url | sub(".*/repos/"; "repos/")
  else null end;

def title:
  .repository.full_name + (subject_path | if . then "#" + (split("/") | last) else "" end)
  as $ref
  | "\(.subject.title) (\($ref))";

def body:
  "GitHub notification (\(.reason)) on a \(.subject.type | snake | gsub("_"; " ")) in "
  + "\(.repository.full_name).";

def task:
  {source: "github", external_id: (.id | tostring), title: title, url: .repository.html_url,
   repo: .repository.full_name, tags: [.reason, (.subject.type | snake)], body: body,
   updated_at, subject: subject_path}
  + (category | if . then {category: .} else {} end);

.[] | task
