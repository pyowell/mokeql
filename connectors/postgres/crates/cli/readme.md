<!-- Modified by MokeQL contributors: show local MokeQL commands -->
# mokeql-postgres-cli

mokeql-postgres-cli is used to configure a deployment of mokeql-postgres.

## Create a configuration

Create a configuration in a new directory using the following commands:

1. Initialize a configuration:

   ```sh
   CONNECTION_URI='<postgres-connection-string>' cargo run --bin mokeql-postgres-cli -- --context='<directory>' initialize
   ```

2. Update the configuration by introspecting the database:

   ```sh
   CONNECTION_URI='<postgres-connection-string>' cargo run --bin mokeql-postgres-cli -- --context='<directory>' update
   ```

## Upgrade a configuration

An older configuration version (e.g. "v3") can be upgraded to a newer one using the `upgrade` command.

```sh
cargo run --bin mokeql-postgres-cli -- upgrade --dir-from <DIR_FROM> --dir-to <DIR_TO>
```

## Native Operations

Native Operations can be listed, added, and deleted using mokeql-postgres-cli:

```sh
$ CONNECTION_URI='<postgres-connection-string>' cargo run --bin mokeql-postgres-cli -- --context='<directory>' native-operation --help
Commands on Native Operations

Usage: mokeql-postgres-cli native-operation <COMMAND>

Commands:
  list    List the existing Native Operations
  create  Create a new Native Operation from a SQL file
  delete  Delete an existing Native Operation from the configuration
  help    Print this message or the help of the given subcommand(s)

Options:
  -h, --help  Print help
```
