# Fish completion for makers
function __cargo_make_tasks
    cargo make --loglevel error --list-all-steps --output-format autocomplete 2>/dev/null
end

complete -c makers -f -a '(__cargo_make_tasks)'
