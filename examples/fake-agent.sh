#!/bin/sh
# 本地假命令行 agent，只用于验证 vibe-loop 内核，不是真的 AI。
# 用法：fake-agent.sh [--resume 会话] <提示词>
# 行为由事件对象（subject）决定：
#   fail-*   一直失败
#   flaky-*  第一次失败，之后成功
#   ask-*    提问，等人回答；看到回答后续接
#   later-*  约 3 秒后复查
#   chain-*  发出同类型新事件，层数逐层加深
#   bad-*    第一次回执 JSON 写错，重写时改对
#   slow-*   跑 8 秒
session=""
prompt=""
while [ $# -gt 0 ]; do
  case "$1" in
    --resume) session="$2"; shift 2 ;;
    *) prompt="$1"; shift ;;
  esac
done
dir="${FAKE_AGENT_DIR:-/tmp/vibe-loop-fake-agent}"
mkdir -p "$dir"
ctx=$(printf '%s\n' "$prompt" | sed -n 's/.*这一轮的资料在 \([^ ]*\)：.*/\1/p')
subject=$(sed -n 's/.*"subject": *"\([^"]*\)".*/\1/p' "$ctx" | head -1)
kind=$(sed -n 's/.*"type": *"\([^"]*\)".*/\1/p' "$ctx" | head -1)
echo "fake-agent: subject=$subject session=${session:-none}" >> "$dir/calls.log"
FENCE='```'

if printf '%s' "$prompt" | grep -q '回执读不懂'; then
  echo "rewritten in $session" >> "$dir/calls.log"
  echo "完成：重写了回执"
  echo "$FENCE"'vibe-loop'
  echo '{"notice":[{"title":"重写后的回执","key":"rewritten"}]}'
  echo "$FENCE"
  echo "session_id:$session"
  exit 0
fi

case "$subject" in
  slow-*) sleep 8 ;;
esac

case "$subject" in
  fail-*)
    echo "没跑成：假 agent 故意失败"
    ;;
  flaky-*)
    n=$(cat "$dir/flaky-$subject" 2>/dev/null || echo 0)
    n=$((n+1)); echo "$n" > "$dir/flaky-$subject"
    if [ "$n" -eq 1 ]; then echo "没跑成：第一次故意失败"; else echo "完成：第二次成功"; fi
    ;;
  ask-*)
    if grep -q '"card"' "$ctx"; then
      chosen=$(python3 -c 'import json,sys; a=json.load(open(sys.argv[1]))["answers"]; print((a[0].get("chosen") or a[0].get("text") or "") if a else "")' "$ctx")
      echo "完成：收到回答 [$chosen] session=[$session] lc=[$LC_ALL|$LANG]"
    else
      echo "完成：需要你决定"
      echo "$FENCE"'vibe-loop'
      echo '{"ask":[{"title":"选哪个方案？","text":"两个都行","options":["方案A","方案B","方案C"],"about":"按所选方案继续","key":"plan"}]}'
      echo "$FENCE"
    fi
    ;;
  later-*)
    if grep -q 'timer.due' "$ctx"; then
      echo "完成：复查完成"
    else
      at=$(date -v+3S +%Y-%m-%dT%H:%M:%S%z | sed 's/\(..\)$/:\1/')
      echo "完成：约好稍后复查"
      echo "$FENCE"'vibe-loop'
      echo "{\"later\":[{\"key\":\"check\",\"at\":\"$at\",\"about\":\"复查一下\"}]}"
      echo "$FENCE"
    fi
    ;;
  chain-*)
    n=$(printf '%s' "$subject" | sed 's/chain-//')
    case "$n" in ''|*[!0-9]*) n=0;; esac
    echo "完成：链条第 $n 层"
    echo "$FENCE"'vibe-loop'
    echo "{\"events\":[{\"id\":\"chain-$((n+1))-$$-$(date +%s)\",\"type\":\"$kind\",\"subject\":\"chain-$((n+1))\"}]}"
    echo "$FENCE"
    ;;
  bad-*)
    echo "完成：回执写错了"
    echo "$FENCE"'vibe-loop'
    echo '{"ask": [oops}'
    echo "$FENCE"
    ;;
  *)
    echo "完成：处理了 $subject"
    ;;
esac
echo "session_id:s-$subject"
