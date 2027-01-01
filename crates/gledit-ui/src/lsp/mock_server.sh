# 結合テストとe2eで使うサーバー役。受け取った本文を引数のファイルへ1行ずつ記録し、
# `initialize` と `shutdown` に応答する。文書の同期はインクリメンタル方式で、保存の通知には
# 本文を含めるように指定する。`initialize` の後には、サーバーからのリクエストと通知を送る。
# 定義、参照、型定義、実装、ホバー、ドキュメント内シンボル、ワークスペースシンボル、
# リネーム、コードアクションの要求には、記録先の名前にそれぞれ `.definition`、`.references`、
# `.typeDefinition`、`.implementation`、`.hover`、`.documentSymbol`、`.workspaceSymbol`、
# `.prepareRename`、`.rename`、`.codeAction`、`.codeActionResolve` を付けたファイルの内容を
# 結果にして応答する。
# ファイルがなければ結果は `null` にし、内容が `silent` なら応答しない。
# 記録先の名前に `.completion` を付けたファイルがあれば、`.` を起動文字にして補完と候補の解決への
# 対応を示し、その内容と `.completionResolve` の内容で応答する。`.completionHold` を付けた
# ファイルがある間は、補完の応答を最大10秒待たせる。
# 記録先の名前に `.diagnostics` を付けたファイルがあれば、`didOpen` の後にその内容を診断の配列
# として通知する。`send` は文字数を長さにするため、ASCIIだけを書く。
log=$1
send() {
  printf 'Content-Length: %d\r\n\r\n%s' "${#1}" "$1"
}
answer() {
  result=null
  [ -f "$log.$1" ] && result=$(cat "$log.$1")
  [ "$result" = silent ] || send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$result}"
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
      providers='"definitionProvider":true,"referencesProvider":true'
      providers="$providers,\"typeDefinitionProvider\":true,\"implementationProvider\":true"
      providers="$providers,\"hoverProvider\":true,\"documentSymbolProvider\":true"
      providers="$providers,\"workspaceSymbolProvider\":true"
      if [ -f "$log.completion" ]; then
        completion='{"triggerCharacters":["."],"resolveProvider":true}'
        providers="$providers,\"completionProvider\":$completion"
      fi
      providers="$providers,\"renameProvider\":{\"prepareProvider\":true}"
      providers="$providers,\"codeActionProvider\":{\"resolveProvider\":true}"
      capabilities="{\"textDocumentSync\":$sync,$providers}"
      send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"capabilities\":$capabilities}}"
      send '{"jsonrpc":"2.0","id":"cfg","method":"workspace/configuration","params":{"items":[{},{}]}}'
      send '{"jsonrpc":"2.0","method":"window/showMessage","params":{"type":2,"message":"mock warning"}}'
      ;;
    *'"method":"textDocument/didOpen"'*)
      if [ -f "$log.diagnostics" ]; then
        uri=$(printf '%s' "$body" | sed -n 's/.*"uri":"\([^"]*\)".*/\1/p')
        params="{\"uri\":\"$uri\",\"version\":1,\"diagnostics\":$(cat "$log.diagnostics")}"
        send "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":$params}"
      fi
      ;;
    *'"method":"textDocument/definition"'*) answer definition ;;
    *'"method":"textDocument/references"'*) answer references ;;
    *'"method":"textDocument/typeDefinition"'*) answer typeDefinition ;;
    *'"method":"textDocument/implementation"'*) answer implementation ;;
    *'"method":"textDocument/hover"'*) answer hover ;;
    *'"method":"textDocument/documentSymbol"'*) answer documentSymbol ;;
    *'"method":"workspace/symbol"'*) answer workspaceSymbol ;;
    *'"method":"textDocument/completion"'*)
      waited=0
      while [ -f "$log.completionHold" ] && [ "$waited" -lt 1000 ]; do
        sleep 0.01
        waited=$((waited + 1))
      done
      answer completion
      ;;
    *'"method":"completionItem/resolve"'*) answer completionResolve ;;
    *'"method":"textDocument/prepareRename"'*) answer prepareRename ;;
    *'"method":"textDocument/rename"'*) answer rename ;;
    *'"method":"textDocument/codeAction"'*) answer codeAction ;;
    *'"method":"codeAction/resolve"'*) answer codeActionResolve ;;
    *'"method":"shutdown"'*) send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":null}" ;;
    *'"method":"exit"'*) exit 0 ;;
  esac
done
