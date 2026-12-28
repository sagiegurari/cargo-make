# Fish completion for cargo-make / makers
function __cargo_make_tasks
    cargo make --loglevel error --list-all-steps --output-format autocomplete 2>/dev/null
end

complete -c cargo-make -f -a '(__cargo_make_tasks)'
complete -c makers -f -a '(__cargo_make_tasks)'
complete -c cargo -n '__fish_seen_subcommand_from make' -f -a '(__cargo_make_tasks)'
