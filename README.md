# stationmaster

Part of [marshalyard](https://github.com/marshalyard), a small modular serverless platform.

Decides who may do what: identities and permissions, modelled on AWS IAM. It holds tenants, users,
groups, roles, accounts and policies, checks who may change them, records every change, and explains
why something is allowed or refused.

> **Status: early.** It works alone. The other components do not ask it yet, so its policies protect
> nothing but itself, and people cannot sign in yet. The
> [design](https://marshalyard.github.io/docs/design/stationmaster.html) covers the whole.

## Try it

You need Rust 1.95 or newer.

```sh
cargo build --release
PATH="$PWD/target/release:$PATH"

# A key for yourself. The command prints the public half.
stationmaster key ops.key
# Make its holder an operator. This works only on the machine, and while stationmaster is stopped.
stationmaster operator add stationmaster.example.yaml ops "$(stationmaster key ops.key)"
stationmaster run stationmaster.example.yaml
```

Then, in another terminal, apply [the example](examples/shop.yaml) and ask about it:

```sh
PATH="$PWD/target/release:$PATH"
export STATIONMASTER_ACCOUNT=stationmaster::account/ops STATIONMASTER_KEY=ops.key
stationmaster apply -f examples/shop.yaml
stationmaster explain --as mira --tenant shop roundhouse:CallFunction function/orders-new
stationmaster explain --as mira --tenant shop roundhouse:CallFunction function/orders-refund
```

```
allowed by stationmaster:shop:policy/run-orders, statement 1
denied by stationmaster:shop:policy/run-orders, statement 2
```

`STATIONMASTER_URL` is the address if it is not `http://localhost:8060`.
[`stationmaster.example.yaml`](stationmaster.example.yaml) shows every setting.

## Run it in a container

```sh
image=ghcr.io/marshalyard/stationmaster:latest
run="docker run --rm -v $PWD/config:/etc/stationmaster:ro -v stationmaster-data:/var/lib/stationmaster"
$run $image operator add /etc/stationmaster/config.yaml ops "$(stationmaster key ops.key)"
$run -p 8060:8060 --stop-timeout 30 $image
```

`config` holds `config.yaml`, which can be just `{}`. It runs as user 65532, needs no capabilities
and works with `--read-only`. Images and binaries are for x86_64 and aarch64; the binaries need glibc
2.36 or newer. A Raspberry Pi has not been tested yet.

## What it holds

Everything has a name, `<component>:<tenant>:<kind>/<name>`. The tenant is empty for what belongs to the
installation.

| Kind | Where | Fields |
|---|---|---|
| `Tenant` | installation | none |
| `User`, a person | installation | none yet |
| `Limit`, what nobody in a tenant may do | installation, with the tenant's name | `statements`, which can only deny |
| `Policy` | either | `statements`, and `attached_to` for the policy of one resource |
| `Group` | either | `members`: users by short name, accounts by whole name; `policies` |
| `Account`, a program or an operator | either | `key`, the public half; `policies` |
| `Role` | tenant | `policies`; `used_by`, who may have it |

- **A user gets permissions through groups only**, in each tenant separately.
- **A new tenant** starts with the policies `admin`, `developer` and `viewer`, and a group `admins` with
  whoever made it. They are ordinary policies, so a tenant can change them.
- **An operator** manages the installation and may do nothing inside a tenant, unless one of its groups
  has them.
- **Whoever may change policies, groups or accounts** in a tenant can give themselves everything in it. A
  limit still applies.
- **What is named somewhere cannot be deleted**, and a policy that names an unknown action, component or
  condition is refused.
- **Names are not unique over time.** `attached_to` policies and `used_by` name others by their name, so
  they also fit someone who later gets the name of someone deleted. Remove them together.

The [design](https://marshalyard.github.io/docs/design/stationmaster.html#policies) says how policies are
written and decided.

## API

A token goes in `Marshalyard-Token`, or in `Authorization: Bearer`. It is signed with the account's key,
which the command line does for you. Bodies are JSON with the fields above.

| Request | For |
|---|---|
| `GET`, `PUT`, `DELETE /v1/tenants/{tenant}/{kind}/{name}` | one thing in a tenant; the kind in lower case |
| `GET /v1/tenants/{tenant}/{kind}` | all of a kind |
| `GET /v1/tenants/{tenant}/changes?after={revision}` | the record of changes, 100 at a time |
| the same without `/tenants/{tenant}` | what belongs to the installation |
| `POST /v1/explain` | `caller`, `action`, `resource` and `facts`: is it allowed, and why |

Each needs a permission, such as `stationmaster:PutGroup` on `stationmaster:shop:group/developers`.

| Status | Why |
|---|---|
| 400 | there is something wrong with the request; the answer says what |
| 401 | the token is missing or not valid, or a clock is wrong |
| 403 | no permission; the log says which policy decided |
| 404 | there is no such thing |
| 409 | something else still names it |

## Operating

- **Back up** everything in `storage.path` while stationmaster is stopped. The database there holds all of
  the above, but no private keys.
- **Locked out?** Stop stationmaster and run `stationmaster operator add <config.yaml> <name> <public
  key>` again. With a tenant's name at the end, it also joins that tenant's `admins`.
- Only one stationmaster can use a database at a time.
- `GET /healthz`, `/readyz` and `/metrics` need no token, so limit who can reach them.
- A change of the config needs a restart.
- Use TLS in front of it when it is reached over a network. A token that is read on the way can be used
  for a minute.

| Metric | |
|---|---|
| `stationmaster_requests_total` | requests, by `status` |
| `stationmaster_things` | what is stored, by `kind` |
| `stationmaster_revision` | the number of the last change |
| `stationmaster_spans_total` | spans that were `exported` or `dropped`, when tracing is on |

## Plan

1. roundhouse and pointsman ask for permission, with their own copy of the policies.
2. People sign in with OpenID Connect, and can assume a role.
3. Functions that call the platform, and backup while it runs.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
