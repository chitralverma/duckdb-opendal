#!/bin/sh
set -eu

admin() {
	method=$1 path=$2 accepted=$3
	shift 3
	status=$(curl -sS -o /tmp/body -w '%{http_code}' -X "$method" \
		-H "Authorization: Bearer $ADMIN_TOKEN" "$@" "$ADMIN_ENDPOINT$path")
	case " $accepted " in
	*" $status "*) ;;
	*) echo "$method $path: HTTP $status: $(cat /tmp/body)" >&2; exit 1 ;;
	esac
}

s3_put() {
	url=$1 file=$2
	status=$(curl -sS -o /tmp/body -w '%{http_code}' \
		--aws-sigv4 "aws:amz:$S3_REGION:s3" --user "$ACCESS_KEY_ID:$SECRET_ACCESS_KEY" \
		-X PUT -T "$file" "$S3_ENDPOINT$url")
	if [ "$status" != "200" ]; then
		echo "PUT $url: HTTP $status: $(cat /tmp/body)" >&2
		exit 1
	fi
}

admin GET /v2/GetClusterStatus 200
if grep -q '"layoutVersion": *0[,}]' /tmp/body; then
	node_id=$(sed -n 's/.*"id": *"\([0-9a-f]\{64\}\)".*/\1/p' /tmp/body | head -n 1)
	admin POST /v2/UpdateClusterLayout 200 -H 'Content-Type: application/json' \
		--data "{\"roles\":[{\"id\":\"$node_id\",\"zone\":\"dc1\",\"capacity\":1073741824,\"tags\":[]}]}"
	admin POST /v2/ApplyClusterLayout 200 -H 'Content-Type: application/json' \
		--data '{"version":1}'
fi

admin POST /v2/ImportKey "200 409" -H 'Content-Type: application/json' \
	--data "{\"accessKeyId\":\"$ACCESS_KEY_ID\",\"secretAccessKey\":\"$SECRET_ACCESS_KEY\",\"name\":\"test-key\"}"

admin POST /v2/CreateBucket "200 409" -H 'Content-Type: application/json' \
	--data '{"globalAlias":"warehouse"}'
admin GET "/v2/GetBucketInfo?globalAlias=warehouse" 200
bucket_id=$(sed -n 's/.*"id": *"\([0-9a-f]\{64\}\)".*/\1/p' /tmp/body | head -n 1)

admin POST /v2/AllowBucketKey 200 -H 'Content-Type: application/json' \
	--data "{\"bucketId\":\"$bucket_id\",\"accessKeyId\":\"$ACCESS_KEY_ID\",\"permissions\":{\"read\":true,\"write\":true,\"owner\":true}}"

for fixture in /fixtures/*; do
	s3_put "/warehouse/external/${fixture##*/}" "$fixture"
done
