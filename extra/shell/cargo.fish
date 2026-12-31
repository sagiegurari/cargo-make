# >>> cargo-make fish completion >>>
# Fish completion for cargo make
function __cargo_make_tasks
    cargo make --loglevel error --list-all-steps --output-format autocomplete 2>/dev/null
end

complete -c cargo -n '__fish_seen_subcommand_from make' -f -a '(__cargo_make_tasks)'
# <<< cargo-make fish completion <<<
