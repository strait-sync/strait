# Quick start

Two walkthroughs, each from an empty machine to a first run and a second one:

- [A GitHub organization to a Forgejo organization](organization.md): the setup the guide leads with. A dedicated Forgejo user owns a dedicated Forgejo organization that no human belongs to, so nobody but Strait can edit the replicas.
- [A GitHub user to a personal Forgejo namespace](personal.md): your own GitHub account to your own Forgejo account. It needs a token that reaches your whole Forgejo account: read its warning before choosing it.

The two mix: a GitHub user to a Forgejo organization, or a GitHub organization to a Forgejo user. Each side follows its own walkthrough: the source's credential from one, the destination's from the other.

Both start from an installed `strait` ([Installation](../installation.md)) and run it by hand. [Running Strait](../running.md) takes it from there.

By default, Strait copies **every repository the source namespace owns but its forks**, archived and private ones included, and creates each replica **private**, under the same name. A destination's [selection](../configuration.md#selection) chooses other repositories, and its [ceiling](../replicas.md#visibility) lets public ones stay public. Try it first on a namespace whose repositories you are happy to copy whole.
