Plain text stays as the source wrote it: a [link](https://example.com), *emphasis*, an entity &amp; and é.

Spans: ⟦#12⟧ is copied, ⟦octo/gadgets#15⟧ isn't, ⟦@alice⟧ is a mention, ⟦octo/widgets#9⟧ was deleted, ⟦https://github.com/octo/widgets/issues/17⟧ is rewritten, ⟦abc1234⟧ and ⟦octo/gadgets@abc1234⟧ are commits, and ⟦GH-18⟧ is copied too.

Forgejo-only syntax: !3, octo/gadgets!4, [[Wiki Page]], @dana@social.example, !team@forge.example and JIRA-42.
Syntax GitHub didn't link here: #5, octo/gadgets#6 and octo/gadgets@abc1234, and a mention @erin_x.
Around punctuation: (!7), [#8], "!9", !10. and !11, then !12

Escaped and encoded: \!13 and &#33;14.

Not syntax: issue#1, a!2, me@example.com, https://example.com/a/b#3, NOTJIRA-, !x and #.

Code is left alone: `!3 [[Page]] #5 @dana@social.example`, and

```
!3 octo/gadgets!4 [[Page]] @dana@social.example #5 JIRA-42
```

    !3 indented code

<pre>!3 #5</pre> and <code>[[Page]]</code> and <a href="https://example.com">!3</a>.
<!-- !3 [[Page]] #5 -->

<details>
<summary>Raw HTML text: !20 and ⟦octo/gadgets#16⟧ and [[Page]]</summary>

Markdown inside the collapse: !21.

</details>

A backtick run in a wiki link: [[a``b]].
