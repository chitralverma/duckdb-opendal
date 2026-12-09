#!/bin/sh
# Provision the Floci s3 tier: buckets, fixtures, and the faults of the `fault` role.
set -eu

request() {
	method=$1 url=$2 accepted=$3
	shift 3
	status=$(curl -sS -o /tmp/body -w '%{http_code}' -X "$method" "$@" "$ENDPOINT$url")
	case " $accepted " in
	*" $status "*) ;;
	*) echo "$method $url: HTTP $status: $(cat /tmp/body)" >&2; exit 1 ;;
	esac
}

for bucket in warehouse vault versioned; do
	request PUT "/$bucket" "200 409"
done
request PUT "/versioned?versioning" 200 --data \
	'<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>'
for fixture in /fixtures/*; do
	request PUT "/warehouse/external/${fixture##*/}" 200 -T "$fixture"
done

trust='{"Statement":[{"Effect":"Allow","Principal":{"AWS":"*"},"Action":"sts:AssumeRole"}]}'
request POST / "200 409" --data "Action=CreateRole&Version=2010-05-08&RoleName=fault" \
	--data-urlencode "AssumeRolePolicyDocument=$trust"

role=arn:aws:iam::000000000000:role/fault
fault() {
	echo "\"$1\":{\"actionId\":\"aws:fis:inject-api-$2\",\"targets\":{\"Roles\":\"fault\"},\"parameters\":{\"service\":\"s3\",\"operations\":\"$3\",\"percentage\":\"100\",\"duration\":\"PT12H\"}}"
}
template="{\"clientToken\":\"$(date +%s)\",\"description\":\"s3 tier faults\",\"roleArn\":\"$role\",\
\"stopConditions\":[{\"source\":\"none\"}],\
\"targets\":{\"fault\":{\"resourceType\":\"aws:iam:role\",\"selectionMode\":\"ALL\",\"resourceArns\":[\"$role\"]}},\
\"actions\":{$(fault completion internal-error CompleteMultipartUpload),$(fault put unavailable-error PutObject)}}"
request POST /experimentTemplates 200 -H 'Content-Type: application/json' --data "$template"
id=$(grep -o '"id":"EXT[^"]*"' /tmp/body | cut -d'"' -f4)
request POST /experiments 200 -H 'Content-Type: application/json' \
	--data "{\"clientToken\":\"$id\",\"experimentTemplateId\":\"$id\"}"
grep -q '"status":"running"' /tmp/body
