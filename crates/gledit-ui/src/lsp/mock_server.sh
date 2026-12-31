# 結合テストとe2eで使うサーバー役。受け取った本文を引数のファイルへ1行ずつ記録し、
# `initialize` と `shutdown` に応答する。文書の同期はインクリメンタル方式で、保存の通知には
# 本文を含めるように指定する。`initialize` の後には、サーバーからのリクエストと通知を送る。
log=$1
send() {
  printf 'Content-Length: %d\r\n\r\n%s' "${#1}" "$1"
}
while :; do
  length=0
  while IFS= read -r line; do
    line=${line%$(printf '\r')}
    [ -n "$line" ] || break
    case $line in
      Content-Length:*) length=${line#Content-Length: } ;;
    esac
  done
  [ "$length" -gt 0 ] || exit 9
  body=$(dd bs=1 count="$length" 2>/dev/null)
  printf '%s\n' "$body" >>"$log"
  id=$(printf '%s' "$body" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case $body in
    *'"method":"initialize"'*)
      sync='{"openClose":true,"change":2,"save":{"includeText":true}}'
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"capabilities\":{\"textDocumentSync\":$sync}}}"
      send '{"jsonrpc":"2.0","id":"cfg","method":"workspace/configuration","params":{"items":[{},{}]}}'
      send '{"jsonrpc":"2.0","method":"window/showMessage","params":{"type":2,"message":"mock warning"}}'
      ;;
    *'"method":"shutdown"'*) send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":null}" ;;
    *'"method":"exit"'*) exit 0 ;;
  esac
done
