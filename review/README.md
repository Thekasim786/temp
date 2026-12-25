# Reviews

Outside reviewers (other AI models, or people) write their findings here. The guide,
with the map of the code and the format, is [docs/REVIEW_GUIDE.md](../docs/REVIEW_GUIDE.md).

- `inbox/`: one Markdown file per review session, `<date>-<reviewer>-<topic>.md`.
  Reviewers add files here and change nothing else in the repository.
- `DECISIONS.md`: the maintainer's answer to each finding (accepted, accepted with
  changes, or declined), with the reason and the commit that applied it.

## Reviews by models on OpenRouter

`review/openrouter.py` sends each area of the code (section 8 of the guide) to models on
OpenRouter, with the guide, and saves each answer here in `inbox/`. Run it yourself in a
terminal: it asks for the key without showing it (or reads `OPENROUTER_API_KEY`) and never
writes it anywhere.

```
python -I review/openrouter.py --list
python -I review/openrouter.py --area confinement
python -I review/openrouter.py --all
```

By default it asks two free models (`z-ai/glm-5.3:free`, `nvidia/nemotron-3-ultra-550b-a55b:free`);
`--model` picks others. Free models may keep what they are sent, so send only code that may
be public. Their answers are claims until checked, like any other review.
Tests: `python -I -m unittest discover -s review -p "test_*.py"`.
