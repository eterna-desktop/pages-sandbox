# @NAME@

An Eterna plugin (`@ID@`).

    eterna-plugin dev .        # link it into the running shell and reload on every save
    eterna-plugin check .      # check the manifest and the files it names
    eterna-plugin build .      # the packaged build, exactly as the catalog builds it
    eterna-plugin unlink @ID@  # take it out of the shell again

Publishing: push this repository, then add `plugins/@ID@.toml` to the catalog repository
(Eterna's `docs/plugins/getting-started.md` walks through it).
