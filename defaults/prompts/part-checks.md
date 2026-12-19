{{#if full_check}}
### The full check
ktask-mk4 runs `{{full_check}}` itself and sends any failure back. It has to pass on the final result before anything is delivered; a repair may be reviewed before it has run. Nobody else runs it or asks for it, whatever the project's own instructions say: it would only be done twice. While working, the developer runs just the tests that cover the change and, before finishing, the format and lint steps of that check when they can run on their own.
{{/if}}
{{#if protected}}
### Protected tests
The owner protects these files: {{protected}}. Do not change, skip, weaken or remove what they check, also not through a helper or a setting. If this task truly cannot be done otherwise, change only what the task requires and say why. Only the owner can approve it, and is asked before delivery.
{{/if}}
