# stationmaster

Part of [marshalyard](https://github.com/marshalyard), a small modular serverless platform.

Decides who may do what: identities and permissions, modelled on AWS IAM. It holds tenants, users,
groups, roles, accounts and policies, checks who may change them, records every change, and explains
why something is allowed or refused.

> **Status: early.** It decides who may call functions in
> [roundhouse](https://github.com/marshalyard/roundhouse) and send events to
> [pointsman](https://github.com/marshalyard/pointsman), and it is ready for
> [goodshed](https://github.com/marshalyard/goodshed), and for signalbox and gatehouse, which are
> being built. People cannot sign in yet. The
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
| `Component`, a program of marshalyard | installation | `component`: `gatehouse`, `goodshed`, `logbook`, `pointsman`, `roundhouse` or `signalbox`; `key`, the public half |

- **A user gets permissions through groups only**, in each tenant separately.
- **A new tenant** starts with the policies `admin`, `developer` and `viewer`, and a group `admins` with
  whoever made it. They are ordinary policies, so a tenant can change them.
- **Whoever may push to goodshed** decides what a function does once that code is deployed. In a new tenant,
  `admin` and `developer` may, and `viewer` may only pull.
- **Reading logs** needs `logbook:SearchLines` on what wrote them, which `admin` and `developer` have. It is not
  named `Read…`, so that `viewer`, which may read everything else, does not have it.
- **Giving a customer an API key** needs `gatehouse:PutKey`, which `admin` has and `developer` does not.
- **Making something public** needs `gatehouse:OpenRoute`, which `admin` has and `developer` does not. Webhooks to
  addresses outside the platform need `signalbox:OpenOutside`, which only operators have.
- **An older tenant keeps its policies.** `admin` covers every action there is, also new ones. Add what is missing to
  the others where that is wanted:

  | Policy | In a tenant from before | Add |
  |---|---|---|
  | `developer` | version 0.3 | `goodshed:*` |
  | `developer` | version 0.4 | `signalbox:Read*`, `gatehouse:CallRoute`, `gatehouse:PutRoute`, `gatehouse:ReadRoute`, `gatehouse:DeleteRoute` |
  | `developer` | from before logbook | `logbook:SearchLines` |
  | `developer` | from before version 0.9 | `gatehouse:SendToChannel`, for subscriptions that send to a browser |
  | `developer` | from before version 0.10 | `gatehouse:ReadKey` |
  | `viewer` | version 0.3 | `goodshed:PullImage` |

- **The name of a tenant** is up to 63 lowercase letters and digits, with `-` between them. A tenant from before
  version 0.4 whose name starts or ends with `-` goes on, but can have nothing in goodshed. Names cannot be changed, so
  make a new tenant for that.
- **A name is used only once.** A deleted tenant's name is refused for a new one, as other components may still keep
  things under it.
- **Deleting a tenant removes all it has:** `stationmaster delete tenant shop` asks you to type the name. Its accounts,
  groups, roles, policies and limit go at once; users belong to the installation and stay. signalbox, pointsman,
  goodshed and logbook then remove what they keep of it, and the tenant shows `deleting`, with what it waits for, until
  each that is registered has. Removing a component's registration ends the wait for it. The tenant `default` cannot be deleted,
  and only a backup brings one back. See the
  [design](https://marshalyard.github.io/docs/design/tenant-deletion.html).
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

## Connecting a component

1. When stationmaster starts, it prints `the public key for components is …`. Put that in the
   component's config, together with stationmaster's address:

   ```yaml
   stationmaster:
     url: http://localhost:8060
     public_key: "3f9a…"
   ```

2. The component then prints its own public key when it starts. Register it with `stationmaster apply`:

   ```yaml
   kind: Component
   name: roundhouse
   component: roundhouse
   key: "b71c…"
   ```

It connects by itself within a minute, and `GET /v1/component/roundhouse` shows its `status`. Until it has
connected once, it answers `503` to everyone. After that it decides with its own copy, so it goes on while
stationmaster is down. A change reaches it at once. The copy holds only the policies that concern it: those
with its own actions, and for signalbox also those about functions, subscriptions and routes.

If `refused` in the `status` is not empty, the component could not read a policy, perhaps because it is
older than stationmaster. It then keeps to the policy's last version, so update the component.

## Tokens for other tools

`stationmaster token --for <component>` prints a token of your account, for tools that cannot sign one
themselves. It is signed on your machine and asks nobody, so it works while stationmaster is down.

```sh
stationmaster token --for goodshed | docker login goodshed.example -u token --password-stdin
curl -H "Marshalyard-Token: $(stationmaster token --for roundhouse)" http://localhost:8090/functions/order-total
```

One for goodshed is valid for an hour, because `docker login` keeps it, and one for any other component
for a minute. Whoever has a token can act as you until it ends, so do not write it to a log.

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
| `POST /v1/component/{name}/accept` | lets a component follow a [restored](#operating) database |
| `DELETE /v1/tenant/{name}?confirm={name}` | a tenant with all it has; `204` once it is gone, or `202` with what it waits for |

Each needs a permission, such as `stationmaster:PutGroup` on `stationmaster:shop:group/developers`.

| Status | Why |
|---|---|
| 400 | there is something wrong with the request; the answer says what |
| 401 | the token is missing or not valid, or a clock is wrong; with `WWW-Authenticate: Bearer` |
| 403 | no permission; the log says which policy decided |
| 404 | there is no such thing |
| 409 | something else still names it |

## Operating

- **Back up** everything in `storage.path` while stationmaster is stopped, and keep it secret. The database
  holds all of the above. `stationmaster.key` is the private key that components trust; without it, each
  one needs a new `public_key` in its config.
- **After restoring a backup,** run `stationmaster restored <config.yaml>` before you start it. Components
  then keep the permissions they have, which may be newer. Compare, and run
  `stationmaster accept <component>` for each one that should follow the backup.
- **Locked out?** Stop stationmaster and run `stationmaster operator add <config.yaml> <name> <public
  key>` again. With a tenant's name at the end, it also joins that tenant's `admins`.
- Only one stationmaster can use a database at a time.
- `GET /healthz`, `/readyz` and `/metrics` need no token, so limit who can reach them.
- A change of the config needs a restart.
- A refusal is a line in the log. The same one is written again only after a minute, with how many there
  were.
- Use TLS in front of it when it is reached over a network. A token that is read on the way can be used
  for a minute.

| Metric | |
|---|---|
| `stationmaster_requests_total` | requests, by `status` |
| `stationmaster_things` | what is stored, by `kind` |
| `stationmaster_revision` | the number of the last change |
| `stationmaster_spans_total` | spans that were `exported` or `dropped`, when tracing is on |

## Logs

With `logbook:` set, what stationmaster says on standard error goes to [logbook](https://github.com/marshalyard/logbook)
too, about `stationmaster::component/stationmaster`.

```yaml
logbook: { url: http://logbook:8030 }
```

It signs the lines with its own key, which logbook has as `stationmaster.public_key`; that takes logbook 0.8 or newer.

## Plan

1. People sign in with OpenID Connect, and can assume a role.
2. Functions that call the platform, and backup while it runs.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
