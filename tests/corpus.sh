#!/usr/bin/env bash
# Generate a deterministic maildir++ corpus.
# usage: corpus.sh <maildir-root> [count]
set -euo pipefail
ROOT="$1"
COUNT="${2:-10000}"
BOXES=("" ".Sent" ".Archive" ".Work" ".Spam")

mkdir -p "$ROOT"/{cur,new,tmp}
for b in "${BOXES[@]}"; do
    [ -n "$b" ] && mkdir -p "$ROOT/$b"/{cur,new,tmp}
done

de=(rechnung angebot vertrag zahlung kunde lieferung)
en=(invoice offer contract payment customer delivery)
fr=(facture contrat paiement client livraison)
es=(factura contrato pago cliente entrega)
filler=(bitte pruefen details woche monat projekt team termin)

for i in $(seq 1 "$COUNT"); do
    lang=$(( i % 4 ))
    case "$lang" in
        0) words=("${de[@]}") ;;
        1) words=("${en[@]}") ;;
        2) words=("${fr[@]}") ;;
        3) words=("${es[@]}") ;;
    esac
    w1="${words[$(( i % ${#words[@]} ))]}"
    w2="${words[$(( (i + 2) % ${#words[@]} ))]}"
    w3="${words[$(( (i + 4) % ${#words[@]} ))]}"
    f1="${filler[$(( i % ${#filler[@]} ))]}"
    box="${BOXES[$(( i % ${#BOXES[@]} ))]}"
    dir="$ROOT"
    [ -n "$box" ] && dir="$ROOT/$box"
    file="$dir/cur/$i.corpus:2,S"
    subject="$w1 $w2 ($i)"
    case $(( i % 13 )) in
        0) subject="Ärger mit $w1 ($i)" ;;
        3) subject="Crème $w2 ($i)" ;;
        7) subject="Re: $w1 $w2 [$i]" ;;
    esac
    spam="NO"
    [ "$box" = ".Spam" ] && spam="YES"
    {
        printf 'From: Sender %d <sender%d@example.com>\n' "$i" "$(( i % 37 ))"
        printf 'To: test@example.com\n'
        printf 'Subject: %s\n' "$subject"
        printf 'Message-ID: <%d@corpus.example.com>\n' "$i"
        printf 'Date: Mon, 14 Dec 2026 10:%02d:%02d +0000\n' "$(( i / 60 % 60 ))" "$(( i % 60 ))"
        printf 'X-Spam-Flag: %s\n' "$spam"
        if [ "$spam" = "YES" ]; then
            printf 'X-Spam-Score: 9.%d\n' "$(( i % 10 ))"
        fi
        printf 'MIME-Version: 1.0\n'
        if [ $(( i % 10 )) -eq 0 ]; then
            printf 'Content-Type: multipart/mixed; boundary="b%d"\n\n' "$i"
            printf -- '--b%d\nContent-Type: text/plain; charset=utf-8\n\n' "$i"
            printf '%s %s %s %s rechnung angebot invoice offer facture contrat factura contrato\n' "$w1" "$w2" "$w3" "$f1"
            printf -- '--b%d\nContent-Type: application/pdf; name="doc%d.pdf"\nContent-Disposition: attachment; filename="doc%d.pdf"\nContent-Transfer-Encoding: base64\n\n' "$i" "$i" "$i"
            printf 'JVBERi0xLjQKJcfsj6IKNSAwIG9iago8PC9MZW5ndGggNj4+c3RyZWFtCmVuZG9iagplbmRvYmoK\n'
            printf -- '--b%d--\n' "$i"
        elif [ $(( i % 5 )) -eq 0 ]; then
            printf 'Content-Type: text/html; charset=utf-8\n\n'
            printf '<html><body><p>%s %s %s %s <b>rechnung</b> angebot</p></body></html>\n' "$w1" "$w2" "$w3" "$f1"
        else
            printf 'Content-Type: text/plain; charset=utf-8\n\n'
            printf '%s %s %s %s\n' "$w1" "$w2" "$w3" "$f1"
            printf 'rechnung angebot invoice offer facture contrat factura contrato\n'
        fi
    } > "$file"
done

echo "generated $COUNT mails in $ROOT"
