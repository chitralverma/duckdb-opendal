#!/bin/sh
set -eu

request() {
	method=$1 url=$2 accepted=$3
	shift 3
	status=$(curl -sS -o /tmp/body -w '%{http_code}' \
		--aws-sigv4 "aws:amz:$REGION:s3" --user "$ACCESS_KEY_ID:$SECRET_ACCESS_KEY" \
		-X "$method" "$@" "$ENDPOINT$url")
	case " $accepted " in
	*" $status "*) ;;
	*) echo "$method $url: HTTP $status: $(cat /tmp/body)" >&2; exit 1 ;;
	esac
}

request PUT /warehouse "200 409"
for fixture in /fixtures/*; do
	request PUT "/warehouse/external/${fixture##*/}" 200 -T "$fixture"
done
